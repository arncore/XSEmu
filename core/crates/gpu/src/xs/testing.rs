//! The classes driven through their tables, as a title drives them: every call below goes through
//! the function in the slot the console's layout names. Windows only (and Wine on vkd3d).

use std::ffi::c_void;
use std::time::Duration;

use super::abi::{Guid, IID_COMMAND_ALLOCATOR, IID_COMMAND_QUEUE, IID_FENCE, IID_GRAPHICS_COMMAND_LIST, IID_XBOX_DMA_COMMAND_LIST};
use super::com::{E_INVALIDARG, Hresult, S_OK, Unknown, edition_of, iface_of};
use super::entry::tests::{skip, title_device};

/// The function in `raw`'s slot named `method`.
pub fn call<F: Copy>(raw: *mut c_void, method: &str) -> F {
    // SAFETY: `raw` is a live object of ours.
    // SAFETY: as above.
    let (layout, edition) = unsafe { (iface_of(raw).layout(), edition_of(raw)) };
    let i = layout.slot_in(method, edition).unwrap_or_else(|| panic!("{} has no {method}", layout.name));
    // SAFETY: an object's first field is its table; `F` is the method's shape.
    unsafe { std::mem::transmute_copy(&*(*raw.cast::<*const usize>()).add(i)) }
}

type Create3 = unsafe extern "system" fn(*mut c_void, *const c_void, *const Guid, *mut *mut c_void) -> Hresult;

fn take(hr: Hresult, out: *mut c_void) -> Unknown {
    if hr != S_OK {
        // SAFETY: a plain query on a live device.
        let removed = super::entry::tests::host_device().map(|d| unsafe { d.GetDeviceRemovedReason() });
        eprintln!("the host device's removed reason: {removed:?}");
    }
    assert_eq!(hr, S_OK);
    // SAFETY: the reference the creation call gave.
    unsafe { Unknown::from_raw(out) }.unwrap()
}

/// Unmaps a view of title memory a test made, retrying while the host refuses with
/// `ERROR_INVALID_PARAMETER`: once the Core has released every heap it opened on the memory, the
/// driver still lets go of the pages a little later on a thread of its own (about 100 ms seen on an
/// RTX 3090), and until then the host refuses to unmap them.
pub fn unmap_retrying(unmap: impl Fn() -> windows::core::Result<()>) {
    let start = std::time::Instant::now();
    loop {
        match unmap() {
            Ok(()) => return,
            Err(e) if e.code() == windows::core::HRESULT::from_win32(87) && start.elapsed() < Duration::from_secs(5) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("the view didn't unmap: {e}"),
        }
    }
}

pub fn queue(d: &Unknown, kind: u32) -> Unknown {
    let desc: [u32; 4] = [kind, 0, 0, 0];
    let f: Create3 = call(d.as_raw(), "CreateCommandQueueX");
    let mut out = std::ptr::null_mut();
    // SAFETY: CreateCommandQueueX's shape with an X description.
    take(unsafe { f(d.as_raw(), desc.as_ptr().cast(), &IID_COMMAND_QUEUE, &mut out) }, out)
}

pub fn allocator(d: &Unknown, kind: u32) -> Unknown {
    let f: unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> Hresult =
        call(d.as_raw(), "CreateCommandAllocator");
    let mut out = std::ptr::null_mut();
    // SAFETY: CreateCommandAllocator's shape.
    take(unsafe { f(d.as_raw(), kind, &IID_COMMAND_ALLOCATOR, &mut out) }, out)
}

/// A list of `kind` recording on `allocator`, made with `CreateCommandListX`.
pub fn list(d: &Unknown, kind: u32, allocator: &Unknown) -> Unknown {
    let f: unsafe extern "system" fn(*mut c_void, *const [u32; 4], *mut c_void, *mut c_void, *const Guid, *mut *mut c_void) -> Hresult =
        call(d.as_raw(), "CreateCommandListX");
    let iid = if kind == 16 { IID_XBOX_DMA_COMMAND_LIST } else { IID_GRAPHICS_COMMAND_LIST };
    let mut out = std::ptr::null_mut();
    // SAFETY: CreateCommandListX's shape.
    take(unsafe { f(d.as_raw(), &[kind, 0, 0, 0], allocator.as_raw(), std::ptr::null_mut(), &iid, &mut out) }, out)
}

pub fn fence(d: &Unknown) -> Unknown {
    let f: unsafe extern "system" fn(*mut c_void, u64, u32, *const Guid, *mut *mut c_void) -> Hresult = call(d.as_raw(), "CreateFence");
    let mut out = std::ptr::null_mut();
    // SAFETY: CreateFence's shape.
    take(unsafe { f(d.as_raw(), 0, 0, &IID_FENCE, &mut out) }, out)
}

pub fn completed(f: &Unknown) -> u64 {
    let g: unsafe extern "system" fn(*mut c_void) -> u64 = call(f.as_raw(), "GetCompletedValue");
    // SAFETY: GetCompletedValue's shape.
    unsafe { g(f.as_raw()) }
}

/// Blocks until `f` reaches `value` (a null event blocks, as on the PC).
pub fn wait_cpu(f: &Unknown, value: u64) {
    let s: unsafe extern "system" fn(*mut c_void, u64, *mut c_void) -> Hresult = call(f.as_raw(), "SetEventOnCompletion");
    // SAFETY: SetEventOnCompletion's shape.
    assert_eq!(unsafe { s(f.as_raw(), value, std::ptr::null_mut()) }, S_OK);
}

pub fn signal(q: &Unknown, f: &Unknown, value: u64) {
    let s: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, u32) -> Hresult = call(q.as_raw(), "SignalX");
    // SAFETY: SignalX's shape.
    assert_eq!(unsafe { s(q.as_raw(), f.as_raw(), value, 0) }, S_OK);
}

pub fn execute(q: &Unknown, lists: &[&Unknown]) {
    let e: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) = call(q.as_raw(), "ExecuteCommandLists");
    let raw: Vec<*mut c_void> = lists.iter().map(|l| l.as_raw()).collect();
    // SAFETY: ExecuteCommandLists's shape.
    unsafe { e(q.as_raw(), raw.len() as u32, raw.as_ptr()) };
}

pub fn close(l: &Unknown) -> Hresult {
    let c: unsafe extern "system" fn(*mut c_void) -> Hresult = call(l.as_raw(), "Close");
    // SAFETY: Close's shape.
    unsafe { c(l.as_raw()) }
}

fn reset(l: &Unknown, a: &Unknown) -> Hresult {
    let r: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> Hresult = call(l.as_raw(), "Reset");
    // SAFETY: Reset's shape.
    unsafe { r(l.as_raw(), a.as_raw(), std::ptr::null_mut()) }
}

fn simple(o: &Unknown, method: &str) -> Hresult {
    let f: unsafe extern "system" fn(*mut c_void) -> Hresult = call(o.as_raw(), method);
    // SAFETY: a method that takes only the object.
    unsafe { f(o.as_raw()) }
}

#[test]
fn queue_fences_move_only_when_the_host_gets_there() {
    let Some(d) = title_device() else { return };
    let q = queue(&d, 0);
    let (gate, done) = (fence(&d), fence(&d));
    let w: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> Hresult = call(q.as_raw(), "Wait");
    // SAFETY: Wait's shape.
    assert_eq!(unsafe { w(q.as_raw(), gate.as_raw(), 1) }, S_OK);
    signal(&q, &done, 1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(completed(&done), 0, "the queue waits on the gate");
    let cpu: unsafe extern "system" fn(*mut c_void, u64) -> Hresult = call(gate.as_raw(), "Signal");
    // SAFETY: Fence::Signal's shape.
    assert_eq!(unsafe { cpu(gate.as_raw(), 1) }, S_OK);
    wait_cpu(&done, 1);
    assert_eq!(completed(&done), 1);
}

#[test]
fn lists_record_and_run_on_every_queue_type() {
    let Some(d) = title_device() else { return };
    for kind in [0u32, 2, 16] {
        let (q, a, f) = (queue(&d, kind), allocator(&d, kind), fence(&d));
        let l = list(&d, kind, &a);
        let get_type: unsafe extern "system" fn(*mut c_void) -> u32 = call(l.as_raw(), "GetType");
        // SAFETY: GetType's shape.
        assert_eq!(unsafe { get_type(l.as_raw()) }, kind);
        let begin: unsafe extern "system" fn(*mut c_void, u32, *const c_void, u32) = call(l.as_raw(), "BeginEvent");
        let end: unsafe extern "system" fn(*mut c_void) = call(l.as_raw(), "EndEvent");
        for frame in 1..=3u64 {
            // SAFETY: the PIX calls' shapes with a 4-byte payload.
            unsafe {
                begin(l.as_raw(), 1, c"abc".as_ptr().cast(), 4);
                end(l.as_raw());
            }
            assert_eq!(close(&l), S_OK);
            execute(&q, &[&l]);
            signal(&q, &f, frame);
            wait_cpu(&f, frame);
            assert_eq!(simple(&a, "Reset"), S_OK);
            assert_eq!(reset(&l, &a), S_OK);
        }
        assert_eq!(close(&l), S_OK);
        let mut desc = [9u32; 4];
        let g: unsafe extern "system" fn(*mut c_void, *mut [u32; 4]) = call(q.as_raw(), "GetDesc");
        // SAFETY: GetDesc's out-pointer shape.
        unsafe { g(q.as_raw(), &mut desc) };
        assert_eq!(desc[0], kind);
    }
}

#[test]
fn a_queue_stalled_on_a_fence_nobody_signals_still_releases() {
    let Some(d) = title_device() else { return };
    let (q, a, gate) = (queue(&d, 0), allocator(&d, 0), fence(&d));
    let l = list(&d, 0, &a);
    assert_eq!(close(&l), S_OK);
    let w: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> Hresult = call(q.as_raw(), "Wait");
    // SAFETY: Wait's shape.
    assert_eq!(unsafe { w(q.as_raw(), gate.as_raw(), 1) }, S_OK);
    execute(&q, &[&l]);
    let start = std::time::Instant::now();
    drop(q);
    assert!(start.elapsed() < std::time::Duration::from_secs(10), "released in {:?}", start.elapsed());
    let s: unsafe extern "system" fn(*mut c_void, u64) -> Hresult = call(gate.as_raw(), "Signal");
    // SAFETY: the fence's CPU Signal.
    assert_eq!(unsafe { s(gate.as_raw(), 1) }, S_OK);
}

/// The function in slot `i` of the object's table.
fn entry(o: &Unknown, i: usize) -> usize {
    // SAFETY: a live object of ours, and a slot inside its table.
    unsafe { *(*o.as_raw().cast::<*const usize>()).add(i) }
}

#[test]
fn an_unmarked_device_serves_the_older_queue_and_list_tables() {
    use super::abi::{COMMAND_QUEUE, DMA_COMMAND_LIST, Edition, GRAPHICS_COMMAND_LIST, MARKERS};
    use super::com::Class;
    let (Some(new), Some(old)) = (title_device(), super::entry::tests::device_in(Edition::Unmarked)) else { return };
    for (kind, list_layout, list_methods) in
        [(0u32, &GRAPHICS_COMMAND_LIST, super::list::GraphicsList::methods()), (16, &DMA_COMMAND_LIST, super::list::DmaList::methods())]
    {
        let (q_old, q_new) = (queue(&old, kind), queue(&new, kind));
        let (a_old, a_new) = (allocator(&old, kind), allocator(&new, kind));
        let (l_old, l_new) = (list(&old, kind, &a_old), list(&new, kind, &a_new));
        // SAFETY: live objects of ours.
        assert_eq!(unsafe { (edition_of(q_old.as_raw()), edition_of(l_old.as_raw())) }, (Edition::Unmarked, Edition::Unmarked));
        let checks = [(&q_old, &q_new, &COMMAND_QUEUE, super::queue::Queue::methods()), (&l_old, &l_new, list_layout, list_methods)];
        for (o, n, layout, methods) in checks {
            for (name, _) in methods.iter().filter(|(m, _)| !MARKERS.contains(m)) {
                let (i_old, i_new) = (layout.slot_in(name, Edition::Unmarked).unwrap(), layout.slot_in(name, Edition::Marked).unwrap());
                assert_eq!(entry(o, i_old), entry(n, i_new), "{}::{name} at {i_old} and {i_new}", layout.name);
            }
        }
        assert_eq!(close(&l_old), S_OK);
        execute(&q_old, &[&l_old]);
        let f = fence(&old);
        let signal: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> Hresult = {
            // SAFETY: slot 14 of the older queue table is Signal.
            unsafe { std::mem::transmute(entry(&q_old, 14)) }
        };
        // SAFETY: Signal's shape.
        assert_eq!(unsafe { signal(q_old.as_raw(), f.as_raw(), 1) }, S_OK);
        wait_cpu(&f, 1);
    }
}

#[test]
fn a_list_of_another_type_is_refused() {
    let Some(d) = title_device() else { return };
    let (direct, dma) = (allocator(&d, 0), allocator(&d, 16));
    let l = list(&d, 0, &direct);
    assert_eq!(close(&l), S_OK);
    assert_eq!(reset(&l, &dma), E_INVALIDARG);
}

#[test]
fn an_open_list_holds_the_queue_until_it_closes() {
    let Some(d) = title_device() else { return };
    let (q, a, f) = (queue(&d, 0), allocator(&d, 0), fence(&d));
    let l = list(&d, 0, &a);
    execute(&q, &[&l]);
    signal(&q, &f, 1);
    simple(&l, "KickoffX");
    let kick: unsafe extern "system" fn(*mut c_void) = call(q.as_raw(), "KickoffX");
    // SAFETY: the queue's KickoffX shape.
    unsafe { kick(q.as_raw()) };
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(completed(&f), 0, "work after an open list waits for it to close");
    assert_eq!(close(&l), S_OK);
    wait_cpu(&f, 1);
}

#[test]
fn a_list_dropped_while_recording_is_reused_closed() {
    let Some(d) = title_device() else { return };
    let a = allocator(&d, 2);
    let f: unsafe extern "system" fn(*mut c_void, *const [u32; 4], *mut c_void, *mut c_void, *const Guid, *mut *mut c_void) -> Hresult =
        call(d.as_raw(), "CreateCommandListX");
    // SAFETY: CreateCommandListX's shape with no out pointer: a validation call, its list dropped open.
    assert_eq!(
        unsafe { f(d.as_raw(), &[2, 0, 0, 0], a.as_raw(), std::ptr::null_mut(), &IID_GRAPHICS_COMMAND_LIST, std::ptr::null_mut()) },
        1
    );
    drop(list(&d, 2, &a));
    for _ in 0..2 {
        let l = list(&d, 2, &a);
        assert_eq!(close(&l), S_OK, "a pooled list resets and records again");
        assert_eq!(reset(&l, &a), S_OK);
        assert_eq!(close(&l), S_OK);
    }
}

#[test]
fn a_queue_goes_away_with_an_open_list_still_streaming_to_it() {
    let Some(d) = title_device() else { return };
    let (q, a) = (queue(&d, 0), allocator(&d, 0));
    let l = list(&d, 0, &a);
    execute(&q, &[&l]);
    let (tx, rx) = std::sync::mpsc::channel();
    let (q, l) = (std::mem::ManuallyDrop::new(q), std::mem::ManuallyDrop::new(l));
    let (q, l) = (q.as_raw() as usize, l.as_raw() as usize);
    std::thread::spawn(move || {
        // SAFETY: the references this test holds, released in the title's order: the list, then the queue.
        unsafe {
            drop(Unknown::from_raw(l as *mut c_void));
            drop(Unknown::from_raw(q as *mut c_void));
        }
        let _ = tx.send(());
    });
    assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "the queue's teardown finished");
}

#[test]
fn the_graphics_list_sends_every_packet_method_to_its_table() {
    let Some(d) = title_device() else { return };
    let a = allocator(&d, 0);
    let l = list(&d, 0, &a);
    let raw = l.as_raw().cast::<u8>();
    // SAFETY: the list object's fields, read as the title's inlined code reads them.
    unsafe {
        assert_eq!(*raw.add(0x10).cast::<u32>(), 0, "m_Type");
        for limit in [0x20, 0x28, 0x30, 0x38] {
            assert_eq!(*raw.add(limit).cast::<u64>(), 0, "put buffer limit at +{limit:#x}");
        }
    }
    assert_eq!(close(&l), S_OK);
}

mod resources {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

    use windows::core::Interface;

    use super::*;
    use crate::xs::abi::{IID_DESCRIPTOR_HEAP, IID_RESOURCE};
    use crate::xs::commands::Barrier;
    use crate::xs::states::STATE_PRESENT;

    pub(super) const DIRECT: u32 = 0;
    pub(super) const DMA: u32 = 16;

    pub(super) fn buffer(width: u64) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        }
    }

    pub(super) fn buffer_uav(width: u64) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..buffer(width) }
    }

    pub(super) fn target(size: u32) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size),
            Height: size,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        }
    }

    pub(super) fn committed(d: &Unknown, heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: u32) -> Unknown {
        type F = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_HEAP_PROPERTIES,
            u32,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult;
        let f: F = call(d.as_raw(), "CreateCommittedResourceX");
        let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateCommittedResource's shape.
        take(unsafe { f(d.as_raw(), &props, 0, desc, state, std::ptr::null(), &IID_RESOURCE, &mut out) }, out)
    }

    pub(super) fn map(r: &Unknown) -> *mut u8 {
        let f: unsafe extern "system" fn(*mut c_void, u32, *const c_void, *mut *mut c_void) -> Hresult = call(r.as_raw(), "Map");
        let mut at = std::ptr::null_mut();
        // SAFETY: Map's shape.
        assert_eq!(unsafe { f(r.as_raw(), 0, std::ptr::null(), &mut at) }, S_OK);
        at.cast()
    }

    pub(super) fn gpu_address(r: &Unknown) -> u64 {
        let f: unsafe extern "system" fn(*mut c_void) -> u64 = call(r.as_raw(), "GetGPUVirtualAddress");
        // SAFETY: GetGPUVirtualAddress's shape.
        unsafe { f(r.as_raw()) }
    }

    /// Runs `record` on a fresh list of `kind` and waits for the GPU to finish it.
    pub(super) fn run(d: &Unknown, kind: u32, record: impl FnOnce(&Unknown)) {
        let (q, a, f) = (queue(d, kind), allocator(d, kind), fence(d));
        let l = list(d, kind, &a);
        record(&l);
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
    }

    pub(super) fn transition(l: &Unknown, r: &Unknown, before: u32, after: u32) {
        let f: unsafe extern "system" fn(*mut c_void, u32, *const Barrier) -> u64 = call(l.as_raw(), "ResourceBarrier");
        let mut b = Barrier::transition(r.as_raw(), 0xffff_ffff, before, after);
        b.flags = 0x1_0000;
        // SAFETY: ResourceBarrier's shape, with the console's flag the host has no use for.
        unsafe { f(l.as_raw(), 1, &b) };
    }

    /// A compute list's barriers name only states the host's compute queue reaches: the console's pixel-shader read is
    /// the non-pixel read there, a DMA list's keep only its copy states, and both lists close.
    #[test]
    fn a_compute_or_dma_lists_barriers_name_only_states_its_queue_reaches() {
        let Some(d) = title_device() else { return };
        let b = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(256), 0x8);
        run(&d, 2, |l| {
            transition(l, &b, 0x8, 0xc0);
            transition(l, &b, 0xc0, 0x8);
        });
        let c = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer(256), 0);
        run(&d, DMA, |l| {
            transition(l, &c, 0, 0x8c0);
            transition(l, &c, 0x8c0, 0);
        });
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// The console's 16-bit BGR targets are made as RGBA8 and its D16_UNORM_S8_UINT depth as D24_UNORM_S8_UINT, each
    /// with the title's clear value, and the depth's views in the title's format clear it.
    #[test]
    fn the_consoles_sixteen_bit_targets_and_depth_are_made_in_formats_the_host_takes() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R24G8_TYPELESS};
        let Some(d) = title_device() else { return };
        type F = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_HEAP_PROPERTIES,
            u32,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const D3D12_CLEAR_VALUE,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult;
        let f: F = call(d.as_raw(), "CreateCommittedResourceX");
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let make = |format: u32, flags: i32, state: u32, clear: D3D12_CLEAR_VALUE_0| {
            let desc = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT(format as i32), Flags: D3D12_RESOURCE_FLAGS(flags), ..target(64) };
            let clear = D3D12_CLEAR_VALUE { Format: desc.Format, Anonymous: clear };
            let mut out = std::ptr::null_mut();
            // SAFETY: CreateCommittedResource's shape, with a clear value.
            take(unsafe { f(d.as_raw(), &props, 0, &desc, state, &clear, &IID_RESOURCE, &mut out) }, out)
        };
        let colour = D3D12_CLEAR_VALUE_0 { Color: [0.0, 0.0, 0.0, 1.0] };
        for (format, flags) in [(85, 0x1), (86, 0x5), (115, 0x1)] {
            let rt = make(format, flags, 0x4, colour);
            // SAFETY: a plain query on a live resource.
            let host = unsafe { super::host_resource(&rt).GetDesc() };
            assert_eq!(host.Format, DXGI_FORMAT_R8G8B8A8_UNORM, "format {format}");
            assert!(host.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET));
        }

        let depth_clear = D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 1.0, Stencil: 0 } };
        let depth = make(118, 0x2, 0x10, depth_clear);
        // SAFETY: a plain query on a live resource.
        assert_eq!(unsafe { super::host_resource(&depth).GetDesc() }.Format, DXGI_FORMAT_R24G8_TYPELESS);
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 2, ..Default::default() };
        let create: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let heap = take(unsafe { create(d.as_raw(), &heap_desc, &IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let start: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetCPUDescriptorHandleForHeapStart");
        // SAFETY: an 8-byte struct return.
        let first = unsafe { start(heap.as_raw()) };
        let stride: unsafe extern "system" fn(*mut c_void, u32) -> u32 = call(d.as_raw(), "GetDescriptorHandleIncrementSize");
        // SAFETY: GetDescriptorHandleIncrementSize's shape.
        let second = first + u64::from(unsafe { stride(d.as_raw(), 3) });
        let described =
            D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT(118), ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() };
        let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_DEPTH_STENCIL_VIEW_DESC, u64) =
            call(d.as_raw(), "CreateDepthStencilView");
        // SAFETY: CreateDepthStencilView's shape, undescribed and in the title's format.
        unsafe {
            view(d.as_raw(), depth.as_raw(), std::ptr::null(), first);
            view(d.as_raw(), depth.as_raw(), &described, second);
        }
        run(&d, DIRECT, |l| {
            let clear: unsafe extern "system" fn(*mut c_void, u64, u32, f32, u8, u32, *const c_void) =
                call(l.as_raw(), "ClearDepthStencilView");
            // SAFETY: ClearDepthStencilView's shape: depth and stencil, the whole view.
            unsafe {
                clear(l.as_raw(), first, 3, 0.5, 1, 0, std::ptr::null());
                clear(l.as_raw(), second, 3, 1.0, 0, 0, std::ptr::null());
            }
        });
        crate::xs::entry::tests::assert_no_debug_errors();

        type Footprints = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_RESOURCE_DESC,
            u32,
            u32,
            u64,
            *mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            *mut u32,
            *mut u64,
            *mut u64,
        );
        let footprints: Footprints = call(d.as_raw(), "GetCopyableFootprints");
        let desc = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT(118), Flags: D3D12_RESOURCE_FLAGS(0x2), ..target(64) };
        let mut layouts = [D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); 2];
        let (mut rows, mut row_bytes, mut total) = ([0u32; 2], [0u64; 2], 0u64);
        // SAFETY: GetCopyableFootprints' shape, with out arrays of two entries.
        unsafe { footprints(d.as_raw(), &desc, 0, 2, 0, layouts.as_mut_ptr(), rows.as_mut_ptr(), row_bytes.as_mut_ptr(), &mut total) };
        assert_eq!(row_bytes, [128, 64], "2-byte depth, then 1-byte stencil");
        assert_eq!(rows, [64, 64]);
        let [depth_plane, stencil_plane] = layouts;
        assert_eq!(depth_plane.Offset, 0);
        assert_eq!(stencil_plane.Offset, (u64::from(depth_plane.Footprint.RowPitch) * 63 + 128).next_multiple_of(512));
        assert_eq!(total, stencil_plane.Offset + u64::from(stencil_plane.Footprint.RowPitch) * 63 + 64);
        assert_eq!((depth_plane.Footprint.Format.0, stencil_plane.Footprint.Format.0), (118, 118));
    }

    /// Depth targets are typeless on the host, so shaders can read them, and a depth view the title
    /// leaves undescribed still clears; GPU-only resources take UAVs where the host allows.
    #[test]
    fn depth_is_typeless_on_the_host_and_gpu_only_resources_take_uavs() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R32_TYPELESS};
        let Some(d) = title_device() else { return };
        let depth_desc =
            D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_D32_FLOAT, Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, ..target(64) };
        let depth = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &depth_desc, 0x10);
        // SAFETY: plain queries on live resources.
        let flags = |r: &Unknown| unsafe { super::host_resource(r).GetDesc() };
        let host = flags(&depth);
        assert_eq!(host.Format, DXGI_FORMAT_R32_TYPELESS);
        assert!(!host.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        let (viewed, _, writable) = crate::xs::resource::target_at(gpu_address(&depth), false).unwrap();
        assert_eq!((viewed.host_format, viewed.viewed.format, writable.is_some()), (39, 40, false));

        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() };
        let create: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let heap = take(unsafe { create(d.as_raw(), &heap_desc, &IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let start: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetCPUDescriptorHandleForHeapStart");
        // SAFETY: an 8-byte struct return.
        let dsv = unsafe { start(heap.as_raw()) };
        let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateDepthStencilView");
        // SAFETY: CreateDepthStencilView's shape, with no description.
        unsafe { view(d.as_raw(), depth.as_raw(), std::ptr::null(), dsv) };
        run(&d, DIRECT, |l| {
            let clear: unsafe extern "system" fn(*mut c_void, u64, u32, f32, u8, u32, *const c_void) =
                call(l.as_raw(), "ClearDepthStencilView");
            // SAFETY: ClearDepthStencilView's shape: depth only, the whole view.
            unsafe { clear(l.as_raw(), dsv, 1, 0.5, 0, 0, std::ptr::null()) };
        });

        let bindless = crate::xs::testing::bindless_of(&d);
        let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(64), 0x4);
        assert_eq!(
            flags(&rt).Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            bindless.typed_uav(28),
            "a render target takes UAVs where its format has typed UAVs"
        );
        let typeless = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT(27), ..target(64) };
        assert_eq!(
            flags(&committed(&d, D3D12_HEAP_TYPE_DEFAULT, &typeless, 0)).Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            bindless.typed_uav(28),
            "a typeless family takes UAVs where a member does"
        );
        let buf = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer(0x1_0000), 0);
        assert!(flags(&buf).Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), "a GPU-only buffer");
        let up = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(0x1_0000), 0xac3);
        assert!(!flags(&up).Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), "an upload buffer can't");
    }

    /// While a pipeline's background compile runs, its host pipeline is "still compiling", counted as a skip and not
    /// waited for under `gpu.skip_compiling`; once the compile ends, the host's answer comes back.
    #[test]
    fn a_pipeline_still_compiling_is_skipped_not_waited_for() {
        use crate::xs::com::{ComPtr, E_FAIL};
        use crate::xs::compile::{COMPILING, Need, Pending};
        use crate::xs::device::Device;
        use crate::xs::pipeline::PipelineState;
        use crate::xs::pipeline_stats::STATS;
        use std::sync::atomic::Ordering;

        let Some(d) = title_device() else { return };
        // SAFETY: the title's device is ours.
        let device = unsafe { ComPtr::<Device>::from_title(d.as_raw()) }.unwrap();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let host = Pending::make_with(true, Need::Ahead, move || {
            gate.lock().unwrap().recv().unwrap();
            Err((E_FAIL, "refused".to_string()))
        });
        let pso = PipelineState::pending_for_tests(device, host, false);
        let skipped = STATS.skipped.load(Ordering::Relaxed);
        let started = std::time::Instant::now();
        assert_eq!(pso.bind(&crate::xs::pipeline::read_none, &std::cell::Cell::new(None)).err().map(|e| e.0), Some(COMPILING));
        assert!(started.elapsed() < Duration::from_secs(5), "not waited for");
        assert!(STATS.skipped.load(Ordering::Relaxed) > skipped, "counted");
        go.send(()).unwrap();
        while pso.bind(&crate::xs::pipeline::read_none, &std::cell::Cell::new(None)).err().map(|e| e.0) == Some(COMPILING) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            pso.bind(&crate::xs::pipeline::read_none, &std::cell::Cell::new(None)).err().map(|e| e.0),
            Some(E_FAIL),
            "the host's answer once compiled"
        );
    }

    /// An indirect call's gathers are left out while its pipeline compiles and its bind would skip it, kept where the bind
    /// waits for the pipeline, and left out of a pipeline whose compile failed.
    #[test]
    fn an_indirect_call_gathers_only_where_its_bind_could_run_it() {
        use crate::xs::com::{ComPtr, E_FAIL};
        use crate::xs::compile::{Need, Pending};
        use crate::xs::device::Device;
        use crate::xs::pipeline::PipelineState;

        let Some(d) = title_device() else { return };
        // SAFETY: the title's device is ours.
        let device = unsafe { ComPtr::<Device>::from_title(d.as_raw()) }.unwrap();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let host = Pending::make_with(true, Need::Ahead, move || {
            gate.lock().unwrap().recv().unwrap();
            Err((E_FAIL, "refused".to_string()))
        });
        let pso = PipelineState::pending_for_tests(device.clone(), host, false);
        assert!(!pso.may_issue(false), "compiling, so a bind skips the call");
        assert!(pso.may_issue(true), "a bind that waits runs it");
        go.send(()).unwrap();
        let done = std::time::Instant::now();
        while pso.bind(&crate::xs::pipeline::read_none, &std::cell::Cell::new(Some(crate::xs::compile::Level::feeds(0)))).is_ok()
            && done.elapsed() < Duration::from_secs(5)
        {}
        assert!(!pso.may_issue(false), "a failed compile runs nothing");
        let waits = PipelineState::pending_for_tests(device, Pending::make_with(true, Need::Ahead, || Err((E_FAIL, String::new()))), true);
        assert!(waits.may_issue(false), "its dispatches wait for it");
    }

    /// A small dispatch's pipeline still compiling is waited for, not skipped, under `gpu.skip_compiling`: the bind gives
    /// the host's answer once the compile ends.
    #[test]
    fn a_small_dispatchs_pipeline_still_compiling_is_waited_for() {
        use crate::xs::com::{ComPtr, E_FAIL};
        use crate::xs::compile::{Need, Pending};
        use crate::xs::device::Device;
        use crate::xs::pipeline::PipelineState;

        let Some(d) = title_device() else { return };
        // SAFETY: the title's device is ours.
        let device = unsafe { ComPtr::<Device>::from_title(d.as_raw()) }.unwrap();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let host = Pending::make_with(true, Need::Ahead, move || {
            gate.lock().unwrap().recv().unwrap();
            Err((E_FAIL, "refused".to_string()))
        });
        let pso = PipelineState::pending_for_tests(device, host, true);
        let release = xsemu_telemetry::thread::spawn("test.release", xsemu_telemetry::thread::Role::Title, move || {
            std::thread::sleep(Duration::from_millis(20));
            go.send(()).unwrap();
        })
        .unwrap();
        assert_eq!(
            pso.bind(&crate::xs::pipeline::read_none, &std::cell::Cell::new(None)).err().map(|e| e.0),
            Some(E_FAIL),
            "the host's answer, waited for"
        );
        release.join().unwrap();
    }

    /// A draw into a presented plane waits for its pipeline still compiling, as a small dispatch does: the bind is asked
    /// to have it.
    #[test]
    fn a_draw_into_a_presented_plane_waits_for_its_pipeline() {
        use crate::xs::com::{ComPtr, E_FAIL};
        use crate::xs::compile::{Need, Pending};
        use crate::xs::device::Device;
        use crate::xs::pipeline::PipelineState;

        let Some(d) = title_device() else { return };
        // SAFETY: the title's device is ours.
        let device = unsafe { ComPtr::<Device>::from_title(d.as_raw()) }.unwrap();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let host = Pending::make_with(true, Need::Ahead, move || {
            gate.lock().unwrap().recv().unwrap();
            Err((E_FAIL, "refused".to_string()))
        });
        let pso = PipelineState::pending_for_tests(device, host, false);
        let release = xsemu_telemetry::thread::spawn("test.release", xsemu_telemetry::thread::Role::Title, move || {
            std::thread::sleep(Duration::from_millis(20));
            go.send(()).unwrap();
        })
        .unwrap();
        assert_eq!(
            pso.bind(&crate::xs::pipeline::read_none, &std::cell::Cell::new(Some(crate::xs::compile::Level::feeds(0)))).err().map(|e| e.0),
            Some(E_FAIL),
            "the host's answer, waited for"
        );
        release.join().unwrap();
    }

    /// A depth target the title also writes through UAVs stays a depth target on the host, and shaders' writes go to a
    /// shadow made by the first view over it: its move into unordered access copies the depth to the shadow, a UAV clear
    /// writes the shadow, and the move out copies it back, in order with a transition after it in the same call, so the depth then reads what the clear wrote. A depth format
    /// no shadow can take (depth and stencil in one texture) is made without its UAV, named under `gpu.log_failures`.
    #[test]
    fn a_depth_target_shaders_also_write_takes_their_writes_through_a_shadow() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        const SITE: &str = "ID3D12Device::CreateCommittedResource/CreatePlacedResource (a depth target shaders also write: made without its UAV, whose reads and writes are lost)";
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        let before = crate::xs::failures::count_here(SITE, crate::xs::com::E_NOTIMPL);
        let desc = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT(53),
            DepthOrArraySize: 6,
            Flags: D3D12_RESOURCE_FLAGS(0x8030_0006_u32 as i32),
            ..target(64)
        };
        let depth = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &desc, 0x10);
        // SAFETY: a plain query on a live resource.
        let host = unsafe { super::host_resource(&depth).GetDesc() };
        assert!(host.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL));
        assert!(!host.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        assert_eq!(crate::xs::failures::count_here(SITE, crate::xs::com::E_NOTIMPL), before, "a shadow takes its writes");
        // SAFETY: the title's resource is ours.
        let res = &unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(depth.as_raw()) }.unwrap().inner;
        assert!(res.depth_shadowed() && res.shadow().is_none(), "no shadow before a view or a move names it");

        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let make_heap: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let heap = take(unsafe { make_heap(d.as_raw(), &heap_desc, &IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let start: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetGPUDescriptorHandleForHeapStart");
        // SAFETY: the method's shape.
        let slot = unsafe { start(heap.as_raw()) };
        let uav: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const crate::xs::views::UavDesc, u64) =
            call(d.as_raw(), "CreateUnorderedAccessView");
        // R16_UNORM over all six slices of mip 0.
        let view = crate::xs::views::UavDesc { format: 56, dimension: 5, view: [0, 0, 6, 0, 0, 0, 0, 0] };
        // SAFETY: the method's shape, into the heap's descriptor.
        unsafe { uav(d.as_raw(), depth.as_raw(), std::ptr::null_mut(), &view, slot) };
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256 * 64), 0x400);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let clear: unsafe extern "system" fn(
                *mut c_void,
                u64,
                u64,
                *mut c_void,
                *const [f32; 4],
                u32,
                *const windows::Win32::Foundation::RECT,
            ) = call(raw, "ClearUnorderedAccessViewFloat");
            transition(l, &depth, 0x10, 0x8);
            // SAFETY: the method's shape, on the heap's descriptor.
            unsafe { clear(raw, slot, slot, depth.as_raw(), &[0.5, 0.0, 0.0, 0.0], 0, std::ptr::null()) };
            // Out of unordered access and on to a copy in one call: the copy back lands before the second transition.
            let both: unsafe extern "system" fn(*mut c_void, u32, *const Barrier) -> u64 = call(raw, "ResourceBarrier");
            let moves =
                [Barrier::transition(depth.as_raw(), 0xffff_ffff, 0x8, 0), Barrier::transition(depth.as_raw(), 0xffff_ffff, 0, 0x800)];
            // SAFETY: ResourceBarrier's shape.
            unsafe { both(raw, 2, moves.as_ptr()) };
            #[repr(C)]
            struct Location {
                resource: *mut c_void,
                kind: u32,
                pad: u32,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            }
            let src = Location { resource: depth.as_raw(), kind: 0, pad: 0, footprint: Default::default() };
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT(53), Width: 64, Height: 64, Depth: 1, RowPitch: 256 },
            };
            let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(raw, "CopyTextureRegion");
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(raw, &dst, 0, 0, 0, &src, std::ptr::null()) };
        });
        assert!(res.shadow().is_some(), "made by its view");
        // SAFETY: a mapped readback buffer of 64 rows of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u16>(), 128 * 64) };
        assert!((0..64).all(|row| got[row * 128..row * 128 + 64].iter().all(|&v| v == 0x8000)), "{:#x?}", &got[..4]);

        let packed = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT(44), DepthOrArraySize: 1, ..desc };
        let _stencil = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &packed, 0x10);
        assert!(crate::xs::failures::count_here(SITE, crate::xs::com::E_NOTIMPL) > before, "depth and stencil in one texture");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A texture the title renders to and writes in R9G9B9E5_SHAREDEXP, which the host does neither with, is stored as
    /// R16G16B16A16_FLOAT: it is made with the title's clear value, a render target view in the title's format clears
    /// it, shader views of the title's format read it with alpha 1, its footprints are the title's format's, and a copy
    /// of it to a buffer is refused by name.
    #[test]
    fn a_texture_rendered_in_a_format_the_host_cant_render_is_stored_wider() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT};
        let Some(d) = title_device() else { return };
        let shared_exponent = DXGI_FORMAT(67);
        let desc = D3D12_RESOURCE_DESC { Format: shared_exponent, Flags: D3D12_RESOURCE_FLAGS(0x5), ..target(64) };
        type F = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_HEAP_PROPERTIES,
            u32,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const D3D12_CLEAR_VALUE,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult;
        let f: F = call(d.as_raw(), "CreateCommittedResourceX");
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let clear = D3D12_CLEAR_VALUE { Format: shared_exponent, Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] } };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateCommittedResource's shape, with a clear value.
        let rt = take(unsafe { f(d.as_raw(), &props, 0, &desc, 0x4, &clear, &IID_RESOURCE, &mut out) }, out);
        // SAFETY: a plain query on a live resource.
        let host = unsafe { super::host_resource(&rt).GetDesc() };
        assert_eq!(host.Format, DXGI_FORMAT_R16G16B16A16_FLOAT);
        assert!(host.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET));
        let (viewed, _, _) = crate::xs::resource::target_at(gpu_address(&rt), false).unwrap();
        assert_eq!(crate::formats::dxgi::view_format(132, viewed.host_format), Some(10), "read as the title's format");

        let (_heap, rtv) = rtv_heap(&d);
        let rtv_desc =
            D3D12_RENDER_TARGET_VIEW_DESC { Format: shared_exponent, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
        let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_RENDER_TARGET_VIEW_DESC, u64) =
            call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: CreateRenderTargetView's shape, in the title's format.
        unsafe { view(d.as_raw(), rt.as_raw(), &rtv_desc, rtv) };
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256 * 64), 0x400);
        run(&d, DIRECT, |l| {
            let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                call(l.as_raw(), "ClearRenderTargetView");
            // SAFETY: ClearRenderTargetView's shape.
            unsafe { clear(l.as_raw(), rtv, &[1.0, 2.0, 3.0, 0.0], 0, std::ptr::null()) };
            transition(l, &rt, 0x4, 0x800);
            #[repr(C)]
            struct Location {
                resource: *mut c_void,
                kind: u32,
                pad: u32,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            }
            let src = Location { resource: rt.as_raw(), kind: 0, pad: 0, footprint: Default::default() };
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: shared_exponent, Width: 64, Height: 64, Depth: 1, RowPitch: 256 },
            };
            let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(l.as_raw(), "CopyTextureRegion");
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
        });
        assert!(
            crate::xs::failures::count_here("ID3D12GraphicsCommandList::CopyTextureRegion", crate::xs::com::E_NOTIMPL) > 0,
            "its bytes aren't the title's"
        );

        type Footprints = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_RESOURCE_DESC,
            u32,
            u32,
            u64,
            *mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            *mut u32,
            *mut u64,
            *mut u64,
        );
        let footprints: Footprints = call(d.as_raw(), "GetCopyableFootprints");
        let mut layout = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut row_bytes = 0u64;
        // SAFETY: the method's shape, one subresource.
        unsafe { footprints(d.as_raw(), &desc, 0, 1, 0, &mut layout, std::ptr::null_mut(), &mut row_bytes, std::ptr::null_mut()) };
        assert_eq!((layout.Footprint.Format, row_bytes), (shared_exponent, 256), "the title's format's rows");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    #[test]
    fn a_transition_barrier_has_the_pcs_layout() {
        let b = Barrier::transition(std::ptr::null_mut(), 7, 0x4, 0x800);
        // SAFETY: a plain 32-byte struct read as words.
        let w: [u32; 8] = unsafe { std::mem::transmute(b) };
        assert_eq!((w[4], w[5], w[6]), (7, 0x4, 0x800), "subresource at +16, before at +20, after at +24");
    }

    fn copy_buffer(l: &Unknown, dst: &Unknown, src: &Unknown, bytes: u64) {
        let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(l.as_raw(), "CopyBufferRegion");
        // SAFETY: CopyBufferRegion's shape.
        unsafe { f(l.as_raw(), dst.as_raw(), 0, src.as_raw(), 0, bytes) };
    }

    #[test]
    fn a_cpu_visible_buffer_is_one_address_for_both_sides() {
        let Some(d) = title_device() else { return };
        let up = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(4096), 0xac3);
        assert_eq!(map(&up) as u64, gpu_address(&up));
        let target = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer(4096), 0);
        let (a, b) = (gpu_address(&target), committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer(4096), 0));
        assert_ne!(a, 0);
        assert_ne!(a, gpu_address(&b), "each GPU-only resource has its own address range");
    }

    #[test]
    fn copies_reach_memory_on_the_direct_and_dma_queues() {
        let Some(d) = title_device() else { return };
        for kind in [DIRECT, DMA] {
            let up = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(4096), 0xac3);
            let gpu = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer(4096), 0x400);
            let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(4096), 0x400);
            let bytes: Vec<u8> = (0..4096u32).map(|i| (i * 7 + kind) as u8).collect();
            // SAFETY: a mapped upload buffer of 4096 bytes.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), map(&up), bytes.len()) };
            run(&d, kind, |l| {
                copy_buffer(l, &gpu, &up, 4096);
                transition(l, &gpu, 0x400, 0x800);
                copy_buffer(l, &back, &gpu, 4096);
            });
            // SAFETY: a mapped readback buffer of 4096 bytes the GPU is done with.
            let got = unsafe { std::slice::from_raw_parts(map(&back), 4096) };
            assert_eq!(got, &bytes[..], "queue type {kind}");
        }
    }

    #[test]
    fn a_clear_through_a_title_descriptor_reaches_the_target() {
        let Some(d) = title_device() else { return };
        let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(16), 0x4);
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 4, ..Default::default() };
        let create: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let heap = take(unsafe { create(d.as_raw(), &heap_desc, &IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let start: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetCPUDescriptorHandleForHeapStart");
        // SAFETY: an 8-byte struct return.
        let first = unsafe { start(heap.as_raw()) };
        let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: CreateRenderTargetView's shape; the view lands in the second descriptor.
        unsafe { view(d.as_raw(), rt.as_raw(), std::ptr::null(), first + 112) };
        // A title copies descriptors as bytes; the copy names the same view.
        // SAFETY: two descriptors of the heap.
        unsafe { std::ptr::copy_nonoverlapping((first + 112) as *const u8, first as *mut u8, 112) };

        let pitch = 256u32;
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(u64::from(pitch) * 16), 0x400);
        let color = [1.0f32, 0.5, 0.0, 1.0];
        run(&d, DIRECT, |l| {
            let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                call(l.as_raw(), "ClearRenderTargetView");
            // SAFETY: ClearRenderTargetView's shape, through the copied descriptor.
            unsafe { clear(l.as_raw(), first, &color, 0, std::ptr::null()) };
            transition(l, &rt, 0x4, 0x800);
            #[repr(C)]
            struct Location {
                resource: *mut c_void,
                kind: u32,
                pad: u32,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            }
            let src = Location { resource: rt.as_raw(), kind: 0, pad: 0, footprint: Default::default() };
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: 16,
                    Height: 16,
                    Depth: 1,
                    RowPitch: pitch,
                },
            };
            let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(l.as_raw(), "CopyTextureRegion");
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
            transition(l, &rt, 0x800, STATE_PRESENT);
        });
        // SAFETY: a mapped readback buffer the GPU is done with.
        let row = unsafe { std::slice::from_raw_parts(map(&back), 64) };
        for px in row.chunks(4) {
            assert_eq!(px, [255, 128, 0, 255]);
        }
    }

    /// A texture placed on title memory holds the title's tiled bytes, untiled, by the time the
    /// title's first submit after placing it runs: every subresource, each element where the
    /// console's layout put it.
    #[test]
    fn a_texture_placed_on_title_memory_is_filled_from_its_tiled_bytes() {
        use crate::formats::xg_layout::{Desc, Surface};
        let Some(d) = title_device() else { return };
        let desc = D3D12_RESOURCE_DESC { Width: 96, Height: 40, DepthOrArraySize: 2, MipLevels: 3, ..target(1) };
        let desc = D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_NONE, ..desc };
        let surface: Surface = crate::xs::states::texture_surface(Desc {
            dimension: 3,
            alignment: 0,
            width: 96,
            height: 40,
            slices: 2,
            mips: 3,
            format: 28,
            samples: 1,
            quality: 0,
            layout: 0,
            flags: 0,
        })
        .unwrap();
        let size = (surface.size() as usize).next_multiple_of(0x10000);
        let mut region = xsemu_memory::Region::reserve(None, size, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, size, xsemu_memory::Protect::ReadWrite).unwrap();
        let tag = |mip: u32, slice: u32, x: u32, y: u32| [x as u8, y as u8, (mip << 4 | slice) as u8, 0xa5];
        let extent = |mip: u32| (96u32 >> mip, 40u32 >> mip);
        // SAFETY: the region's committed pages.
        let tiled = unsafe { std::slice::from_raw_parts_mut(region.base() as *mut u8, size) };
        for slice in 0..2 {
            for mip in 0..3 {
                let (w, h) = extent(mip);
                for y in 0..h {
                    for x in 0..w {
                        let at = surface.element_offset(0, mip, x.into(), y, slice, 0).unwrap().offset as usize;
                        tiled[at..at + 4].copy_from_slice(&tag(mip, slice, x, y));
                    }
                }
            }
        }
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
        let texture = take(unsafe { f(d.as_raw(), region.base(), &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
        let mut out = std::ptr::null_mut();
        // SAFETY: as above: a second texture on the same memory, released before the submit fills it.
        drop(take(unsafe { f(d.as_raw(), region.base(), &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out));
        let back = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(6 * 0x8000), 0x400);
        #[repr(C)]
        struct Location {
            resource: *mut c_void,
            kind: u32,
            pad: u32,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        }
        let subresources = [(0u32, 0u32), (1, 0), (2, 0), (0, 1), (1, 1), (2, 1)];
        run(&d, DIRECT, |l| {
            transition(l, &texture, 0x80, 0x800);
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(l.as_raw(), "CopyTextureRegion");
            for (i, &(mip, _)) in subresources.iter().enumerate() {
                let (w, h) = extent(mip);
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: i as u64 * 0x8000,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: w,
                        Height: h,
                        Depth: 1,
                        RowPitch: 512,
                    },
                };
                let src = Location {
                    resource: texture.as_raw(),
                    kind: 0,
                    pad: 0,
                    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: i as u64, ..Default::default() },
                };
                let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
                // SAFETY: CopyTextureRegion's shape.
                unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
            }
            transition(l, &texture, 0x800, 0x80);
        });
        // SAFETY: a mapped readback buffer the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back), 6 * 0x8000) };
        for (i, &(mip, slice)) in subresources.iter().enumerate() {
            let (w, h) = extent(mip);
            for y in 0..h {
                for x in 0..w {
                    let at = i * 0x8000 + y as usize * 512 + x as usize * 4;
                    assert_eq!(got[at..at + 4], tag(mip, slice, x, y), "mip {mip}, slice {slice}, ({x}, {y})");
                }
            }
        }
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// The GPU untile fills a placed texture as the CPU untile would: every subresource of textures of 1-, 2-, 4- and
    /// 16-byte elements and block-compressed ones, from bytes that differ everywhere in an allocation the host holds
    /// open as a heap, on a device of its own that untiles on the GPU.
    #[test]
    fn the_gpu_untile_fills_every_subresource_as_the_cpu_untile_does() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

        use crate::formats::xg_layout::Desc;
        use crate::xs::untile::{self, Rows};
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        // SAFETY: a device of ours.
        let dev = &unsafe { crate::xs::com::downcast::<crate::xs::device::Device>(d.as_raw()) }.unwrap().inner;
        dev.fills.force_gpu.store(true, std::sync::atomic::Ordering::Relaxed);
        crate::xs::untile_gpu::set_verify(1);
        let verified = crate::xs::fill::VERIFIED.load(std::sync::atomic::Ordering::Relaxed);
        #[repr(C)]
        struct Location {
            resource: *mut c_void,
            kind: u32,
            pad: u32,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        }
        for (format, width, height, slices, mips) in [
            (28u32, 96u32, 40u32, 2u16, 3u16),
            (61, 200, 72, 1, 4),
            (49, 130, 70, 1, 3),
            (2, 64, 64, 1, 2),
            (71, 256, 128, 2, 5),
            (98, 128, 128, 1, 4),
        ] {
            let console = Desc {
                dimension: 3,
                alignment: 0,
                width: width.into(),
                height,
                slices,
                mips,
                format,
                samples: 1,
                quality: 0,
                layout: 0,
                flags: 0,
            };
            let surface = crate::xs::states::texture_surface(console).unwrap();
            let size = (surface.size() as usize).next_multiple_of(0x10000);
            let mut region = xsemu_memory::Region::reserve(None, size, xsemu_telemetry::Owner::TitleGraphics).unwrap();
            region.commit(0, size, xsemu_memory::Protect::ReadWrite).unwrap();
            // SAFETY: the region's committed pages, written before the texture is placed on them.
            let tiled = unsafe { std::slice::from_raw_parts_mut(region.base() as *mut u8, size) };
            for (i, b) in tiled.iter_mut().enumerate() {
                *b = (i ^ (i >> 8) ^ (i >> 16)).wrapping_mul(31) as u8;
            }
            // Opened as a heap before the texture is placed, as an allocation holding a placed buffer is: write
            // tracking arms a texture's pages read-only, and the host opens no heap over armed pages.
            let Ok(_heap) = dev.chunks.open(&dev.gpu.device, &dev.bindless, region.base(), 8) else {
                skip("this host's D3D12 cannot open title memory as a heap");
                return;
            };
            let desc = D3D12_RESOURCE_DESC {
                Width: width.into(),
                Height: height,
                DepthOrArraySize: slices,
                MipLevels: mips,
                Format: DXGI_FORMAT(format as i32),
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..target(1)
            };
            let f: unsafe extern "system" fn(
                *mut c_void,
                u64,
                *const D3D12_RESOURCE_DESC,
                u32,
                *const c_void,
                *const Guid,
                *mut *mut c_void,
            ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
            let mut out = std::ptr::null_mut();
            // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
            let texture = take(unsafe { f(d.as_raw(), region.base(), &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
            let host = host_resource(&texture);
            let count = u32::from(mips) * u32::from(slices);
            let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
            let mut rows = vec![0u32; count as usize];
            let mut row_bytes = vec![0u64; count as usize];
            let mut total = 0u64;
            // SAFETY: arrays of `count` entries each.
            unsafe {
                dev.gpu.device.GetCopyableFootprints(
                    &host.GetDesc(),
                    0,
                    count,
                    0,
                    Some(footprints.as_mut_ptr()),
                    Some(rows.as_mut_ptr()),
                    Some(row_bytes.as_mut_ptr()),
                    Some(&mut total),
                )
            };
            let back = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(total), 0x400);
            let before = dev.fills.gpu_untiled.load(std::sync::atomic::Ordering::Relaxed);
            run(&d, DIRECT, |l| {
                transition(l, &texture, 0x80, 0x800);
                let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                    call(l.as_raw(), "CopyTextureRegion");
                for (i, footprint) in footprints.iter().enumerate() {
                    let src = Location {
                        resource: texture.as_raw(),
                        kind: 0,
                        pad: 0,
                        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: i as u64, ..Default::default() },
                    };
                    let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint: *footprint };
                    // SAFETY: CopyTextureRegion's shape.
                    unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
                }
                transition(l, &texture, 0x800, 0x80);
            });
            let untiled = dev.fills.gpu_untiled.load(std::sync::atomic::Ordering::Relaxed) - before;
            assert_eq!(
                untiled,
                u64::from(count),
                "format {format}: every subresource untiled on the GPU; left on the CPU: {:?}",
                crate::xs::fill::CPU_WHY.lock().unwrap()
            );
            // SAFETY: a mapped readback buffer the GPU is done with.
            let got = unsafe { std::slice::from_raw_parts(map(&back), total as usize) };
            let mut want = vec![0u8; total as usize];
            for (i, f) in footprints.iter().enumerate() {
                let (mip, slice) = (i as u32 % u32::from(mips), i as u32 / u32::from(mips));
                let r = Rows {
                    mip,
                    slice,
                    offset: f.Offset as usize,
                    pitch: f.Footprint.RowPitch as usize,
                    rows: rows[i],
                    row_bytes: row_bytes[i] as usize,
                    depth: 1,
                };
                assert!(untile::untile(&surface, tiled, &r, &mut want), "format {format}, {r:?}");
                for y in 0..r.rows as usize {
                    let at = r.offset + y * r.pitch;
                    assert_eq!(got[at..at + r.row_bytes], want[at..at + r.row_bytes], "format {format}, mip {mip}, slice {slice}, row {y}");
                }
            }
            drop(texture);
        }
        run(&d, DIRECT, |_| {});
        assert!(crate::xs::fill::VERIFIED.load(std::sync::atomic::Ordering::Relaxed) > verified, "gpu.untile_verify read untiles back");

        // Two textures filled by one submit: gpu.untile_verify checks each of them.
        let verified = crate::xs::fill::VERIFIED.load(std::sync::atomic::Ordering::Relaxed);
        let size = 0x10000;
        let desc = D3D12_RESOURCE_DESC {
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(28),
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..target(1)
        };
        let place: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let placed: Vec<_> = (0..2)
            .map(|_| {
                let mut region = xsemu_memory::Region::reserve(None, size, xsemu_telemetry::Owner::TitleGraphics).unwrap();
                region.commit(0, size, xsemu_memory::Protect::ReadWrite).unwrap();
                let heap = dev.chunks.open(&dev.gpu.device, &dev.bindless, region.base(), 8).unwrap();
                let mut out = std::ptr::null_mut();
                // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
                let texture =
                    take(unsafe { place(d.as_raw(), region.base(), &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
                (region, heap, texture)
            })
            .collect();
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        // SAFETY: one footprint for one subresource.
        unsafe {
            dev.gpu.device.GetCopyableFootprints(
                &host_resource(&placed[0].2).GetDesc(),
                0,
                1,
                0,
                Some(&mut footprint),
                None,
                None,
                Some(&mut total),
            )
        };
        let stride = total.next_multiple_of(512);
        let back = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(stride * 2), 0x400);
        run(&d, DIRECT, |l| {
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(l.as_raw(), "CopyTextureRegion");
            for (i, (.., texture)) in placed.iter().enumerate() {
                transition(l, texture, 0x80, 0x800);
                let src =
                    Location { resource: texture.as_raw(), kind: 0, pad: 0, footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default() };
                let into = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: stride * i as u64, ..footprint };
                let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint: into };
                // SAFETY: CopyTextureRegion's shape.
                unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
                transition(l, texture, 0x800, 0x80);
            }
        });
        run(&d, DIRECT, |_| {});
        drop(placed);
        crate::xs::untile_gpu::set_verify(0);
        assert_eq!(crate::xs::fill::VERIFIED.load(std::sync::atomic::Ordering::Relaxed) - verified, 2, "both textures of one fill checked");
        assert_eq!(crate::xs::fill::MISMATCHED.load(std::sync::atomic::Ordering::Relaxed), 0, "and each matched the CPU untile");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A fill layout packs any subset of a texture's subresources where `GetCopyableFootprints`, asked one at a time
    /// from where the last one ended, puts them; and textures of the same description share one layout.
    #[test]
    fn a_fill_layout_packs_subresources_as_the_host_places_them_and_is_shared() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        // SAFETY: a device of ours.
        let dev = &unsafe { crate::xs::com::downcast::<crate::xs::device::Device>(d.as_raw()) }.unwrap().inner;
        let place: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut regions = Vec::new();
        let mut placed = |dimension, layout: i32, format: u32, width: u64, height: u32, depth: u16, mips: u16| {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: dimension,
                Width: width,
                Height: height,
                DepthOrArraySize: depth,
                MipLevels: mips,
                Format: DXGI_FORMAT(format as i32),
                Flags: D3D12_RESOURCE_FLAG_NONE,
                Layout: D3D12_TEXTURE_LAYOUT(layout),
                ..target(1)
            };
            let size = 0x40_0000;
            let mut region = xsemu_memory::Region::reserve(None, size, xsemu_telemetry::Owner::TitleGraphics).unwrap();
            region.commit(0, size, xsemu_memory::Protect::ReadWrite).unwrap();
            let mut out = std::ptr::null_mut();
            // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
            let texture = take(unsafe { place(d.as_raw(), region.base(), &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
            regions.push(region);
            texture
        };
        let resource = |t: &Unknown| {
            // SAFETY: a live resource of ours.
            unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(t.as_raw()) }.unwrap()
        };
        let textures = [
            placed(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 0, 28, 200, 120, 3, 5),
            placed(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 0, 71, 256, 128, 2, 6),
            placed(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 0, 61, 130, 70, 1, 3),
            placed(D3D12_RESOURCE_DIMENSION_TEXTURE3D, 261, 28, 64, 16, 8, 4),
        ];
        for texture in &textures {
            let r = resource(texture);
            let layout = crate::xs::fill::Layout::new(&dev.gpu.device, &r.inner).expect("a layout");
            let host = host_resource(texture);
            // SAFETY: a valid resource.
            let desc = unsafe { host.GetDesc() };
            let count = layout.subresources() as u32;
            let subsets: Vec<Vec<u32>> = [u32::MAX, 0x5555_5555, 0xaaaa_aaaa, 0x3333_3333, 0x0f0f_0f0f, 0x9249_2492, 0x1]
                .into_iter()
                .map(|bits| (0..count).filter(|i| bits >> (i % 32) & 1 != 0).collect())
                .chain([vec![count - 1]])
                .collect();
            for wanted in subsets {
                let (packed, end) = layout.pack(&wanted);
                let mut at = 0u64;
                for (&i, (j, f, rows)) in wanted.iter().zip(&packed) {
                    let mut want = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                    let (mut n, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
                    // SAFETY: one entry each.
                    unsafe {
                        dev.gpu.device.GetCopyableFootprints(
                            &desc,
                            i,
                            1,
                            at,
                            Some(&mut want),
                            Some(&mut n),
                            Some(&mut row_bytes),
                            Some(&mut bytes),
                        )
                    };
                    at = (want.Offset + bytes).next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT));
                    assert_eq!(*j, i);
                    assert_eq!(
                        (f.Offset, f.Footprint.Width, f.Footprint.Height, f.Footprint.Depth, f.Footprint.RowPitch, f.Footprint.Format),
                        (
                            want.Offset,
                            want.Footprint.Width,
                            want.Footprint.Height,
                            want.Footprint.Depth,
                            want.Footprint.RowPitch,
                            want.Footprint.Format
                        ),
                        "subresource {i} of {wanted:?}"
                    );
                    assert_eq!(
                        (rows.offset as u64, rows.pitch as u32, rows.rows, rows.row_bytes as u64, rows.depth),
                        (want.Offset, want.Footprint.RowPitch, n, row_bytes, want.Footprint.Depth),
                        "subresource {i}"
                    );
                    let mips = u32::from(desc.MipLevels);
                    assert_eq!((rows.mip, rows.slice), (i % mips, i / mips));
                }
                assert_eq!(end, at, "{wanted:?}");
            }
        }
        let twin = placed(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 0, 28, 200, 120, 3, 5);
        let (a, b, other) = (resource(&textures[0]), resource(&twin), resource(&textures[1]));
        let la = dev.fills.layout(&dev.gpu.device, &a.inner).unwrap();
        let lb = dev.fills.layout(&dev.gpu.device, &b.inner).unwrap();
        let lo = dev.fills.layout(&dev.gpu.device, &other.inner).unwrap();
        assert!(std::sync::Arc::ptr_eq(&la, &lb), "one layout for one description");
        assert!(!std::sync::Arc::ptr_eq(&la, &lo), "another for another");
        drop((la, lb, lo, textures, twin));
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A texture placed on title memory with only some of its pages mapped takes host memory for the subresources
    /// mapped and no more: each subresource gets its tiles once a page of it is mapped, and gives them back once none
    /// is, and what a mapped subresource holds is the title's bytes.
    #[test]
    fn a_placed_texture_takes_tiles_only_for_the_subresources_mapped() {
        use windows::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};

        use crate::formats::xg_layout::{Desc, Surface};
        let Some(d) = title_device() else { return };
        const SIDE: u32 = 1024;
        let desc = D3D12_RESOURCE_DESC { Width: SIDE.into(), Height: SIDE, MipLevels: 3, Flags: D3D12_RESOURCE_FLAG_NONE, ..target(1) };
        let surface: Surface = crate::xs::states::texture_surface(Desc {
            dimension: 3,
            alignment: 0,
            width: SIDE.into(),
            height: SIDE,
            slices: 1,
            mips: 3,
            format: 28,
            samples: 1,
            quality: 0,
            layout: 0,
            flags: 0,
        })
        .unwrap();
        let size = (surface.size() as usize).next_multiple_of(0x10000);
        let pages = |mip: u32| {
            let r = surface.plane().mip_range_in_slice(0, mip).unwrap();
            (r.start & !0xffff) as usize..(r.end as usize).next_multiple_of(0x10000)
        };
        let (top, rest) = (pages(0), pages(1).start.min(pages(2).start)..pages(1).end.max(pages(2).end));
        assert!(top.end <= rest.start || rest.end <= top.start, "mip 0 shares no page with the others");
        let mut region = xsemu_memory::Region::reserve(None, size, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(rest.start, rest.len(), xsemu_memory::Protect::ReadWrite).unwrap();
        let base = region.base();
        let tag = |mip: u32, x: u32, y: u32| [x as u8, y as u8, mip as u8, 0xa5];
        let extent = |mip: u32| SIDE >> mip;
        let write = |mip: u32| {
            for y in 0..extent(mip) {
                for x in 0..extent(mip) {
                    let at = surface.element_offset(0, mip, x.into(), y, 0, 0).unwrap().offset;
                    // SAFETY: a committed page of the region.
                    unsafe { std::ptr::copy_nonoverlapping(tag(mip, x, y).as_ptr(), (base + at) as *mut u8, 4) };
                }
            }
        };
        write(1);
        write(2);
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
        let texture = take(unsafe { f(d.as_raw(), region.base(), &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
        // SAFETY: one of our resources.
        let placed = unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(texture.as_raw()) }.unwrap();
        let Some(reserved) = placed.inner.reserved() else {
            skip("this host's tiled resources can't leave a texture's tiles unmapped");
            return;
        };
        let back = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(6 << 20), 0x400);
        let at = |mip: u32| [0u64, 4 << 20, 5 << 20][mip as usize];
        #[repr(C)]
        struct Location {
            resource: *mut c_void,
            kind: u32,
            pad: u32,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        }
        let read = || {
            run(&d, DIRECT, |l| {
                transition(l, &texture, 0x80, 0x800);
                let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                    call(l.as_raw(), "CopyTextureRegion");
                for mip in 0..3 {
                    let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: at(mip),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: extent(mip),
                            Height: extent(mip),
                            Depth: 1,
                            RowPitch: extent(mip) * 4,
                        },
                    };
                    let src = Location {
                        resource: texture.as_raw(),
                        kind: 0,
                        pad: 0,
                        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: mip.into(), ..Default::default() },
                    };
                    let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
                    // SAFETY: CopyTextureRegion's shape.
                    unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
                }
                transition(l, &texture, 0x800, 0x80);
            });
            // SAFETY: a mapped readback buffer the GPU is done with.
            unsafe { std::slice::from_raw_parts(map(&back), 6 << 20) }.to_vec()
        };
        let holds = |got: &[u8], mip: u32| {
            (0..extent(mip)).all(|y| {
                (0..extent(mip)).all(|x| {
                    let i = (at(mip) + u64::from((y * extent(mip) + x) * 4)) as usize;
                    got[i..i + 4] == tag(mip, x, y)
                })
            })
        };
        const TILE: u64 = 0x1_0000;
        let got = read();
        assert!(!reserved.mapped(0) && reserved.mapped(1) && reserved.mapped(2), "tiles for the mips mapped");
        assert_eq!(reserved.bytes(), (16 + 4) * TILE, "a 512² mip is 16 tiles, a 256² one 4");
        assert!(holds(&got, 1) && holds(&got, 2), "the mapped mips hold the title's bytes");
        assert!(got[..(4 << 20)].iter().all(|&b| b == 0), "mip 0, with no tiles, reads as zeros");

        region.commit(top.start, top.len(), xsemu_memory::Protect::ReadWrite).unwrap();
        write(0);
        xsemu_memory::watch::replaced(region.base() + top.start as u64, top.len() as u64);
        let got = read();
        assert!(reserved.mapped(0), "mip 0 takes its tiles once its pages are mapped");
        assert_eq!(reserved.bytes(), (64 + 16 + 4) * TILE);
        assert!(holds(&got, 0), "and holds the title's bytes");

        // SAFETY: the region's own pages, which nothing else uses.
        unsafe { VirtualFree((region.base() + top.start as u64) as *mut c_void, top.len(), MEM_DECOMMIT).unwrap() };
        xsemu_memory::watch::replaced(region.base() + top.start as u64, top.len() as u64);
        read();
        assert!(!reserved.mapped(0), "and gives them back once none of its pages is");
        assert_eq!(reserved.bytes(), (16 + 4) * TILE);
        drop(texture);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A texture the title placed over an older one it keeps, in another layout, owns their pages: once they are written, the older one
    /// gives its tiles back instead of taking the newer one's bytes, and takes them again, with what the pages hold
    /// then, once it's used again or the texture used after it goes.
    #[test]
    fn a_texture_placed_over_an_older_one_takes_its_tiles_once_their_pages_are_written() {
        const SIDE: u32 = 512;
        const TILE: u64 = 0x1_0000;
        let Some(d) = title_device() else { return };
        let desc = D3D12_RESOURCE_DESC { Width: SIDE.into(), Height: SIDE, MipLevels: 1, Flags: D3D12_RESOURCE_FLAG_NONE, ..target(1) };
        let size = 4 * (SIDE * SIDE) as usize;
        let mut region = xsemu_memory::Region::reserve(None, size, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, size, xsemu_memory::Protect::ReadWrite).unwrap();
        let base = region.base();
        let write = |b: u8| {
            // SAFETY: the region's committed pages.
            unsafe { std::ptr::write_bytes(base as *mut u8, b, size) };
            xsemu_memory::watch::replaced(base, size as u64);
        };
        write(0x11);
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let place = |desc: &D3D12_RESOURCE_DESC| {
            let mut out = std::ptr::null_mut();
            // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
            take(unsafe { f(d.as_raw(), base, desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out)
        };
        let submit = || run(&d, DIRECT, |_| {});
        let older = place(&desc);
        // SAFETY: one of our resources.
        let old = unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(older.as_raw()) }.unwrap();
        let Some(old_tiles) = old.inner.reserved() else {
            skip("this host's tiled resources can't leave a texture's tiles unmapped");
            return;
        };
        submit();
        assert_eq!(old_tiles.bytes(), 16 * TILE, "a 512² texture of 4 bytes a texel is 16 tiles");

        let newer = place(&D3D12_RESOURCE_DESC { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UINT, ..desc });
        // SAFETY: one of our resources.
        let new = unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(newer.as_raw()) }.unwrap();
        submit();
        assert!(old_tiles.mapped(0), "placing a texture over it writes none of its pages");
        assert!(new.inner.reserved().unwrap().mapped(0));

        write(0x22);
        submit();
        assert!(!old_tiles.mapped(0), "the pages written are the newer texture's");
        let new_tiles = new.inner.reserved().unwrap();
        assert!(new_tiles.mapped(0));

        old.inner.device.inner.fills.touch(&old.inner);
        submit();
        assert_eq!(old_tiles.bytes(), 16 * TILE, "used again, the older texture takes its tiles again");
        write(0x33);
        submit();
        assert!(old_tiles.mapped(0));
        assert!(!new_tiles.mapped(0), "and the pages written since are its own");

        drop(older);
        submit();
        assert_eq!(new_tiles.bytes(), 16 * TILE, "with the texture used after it gone, its pages are the newer one's again");
        drop(newer);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Small textures placed on title memory share one host heap instead of taking 64 KiB each, and
    /// the heap goes with the last of them.
    #[test]
    fn small_placed_textures_share_a_host_heap() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT;
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        // SAFETY: the title's device is ours.
        let device = unsafe { crate::xs::com::downcast::<crate::xs::device::Device>(d.as_raw()) }.unwrap();
        let desc = D3D12_RESOURCE_DESC { Height: 4, Format: DXGI_FORMAT_R16G16B16A16_FLOAT, Flags: D3D12_RESOURCE_FLAG_NONE, ..target(16) };
        let mut region = xsemu_memory::Region::reserve(None, 0x10000, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, 0x10000, xsemu_memory::Protect::ReadWrite).unwrap();
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let textures: Vec<Unknown> = (0..64u64)
            .map(|i| {
                let mut out = std::ptr::null_mut();
                // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
                take(unsafe { f(d.as_raw(), region.base() + i * 0x400, &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out)
            })
            .collect();
        assert_eq!(device.inner.small.heaps(), 1, "64 textures of 512 bytes in one heap");
        // SAFETY: one of our resources.
        let held = unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(textures[0].as_raw()) }.unwrap().inner.host().clone();
        drop(textures);
        assert_eq!(device.inner.small.heaps(), 1, "a host texture still held elsewhere (a fill in flight) keeps its room");
        drop(held);
        assert_eq!(device.inner.small.heaps(), 0, "the heap goes with its last texture");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A texture whose pages the title unmaps between its fill's plan and its untile is filled with
    /// zeros where they were, instead of the read faulting (run 331).
    #[test]
    fn a_texture_unmapped_while_its_fill_runs_is_filled_without_faulting() {
        let Some(d) = title_device() else { return };
        let desc = D3D12_RESOURCE_DESC { Width: 64, Height: 64, Flags: D3D12_RESOURCE_FLAG_NONE, ..target(1) };
        let size = 0x10000;
        let mut region = xsemu_memory::Region::reserve(None, size, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, size, xsemu_memory::Protect::ReadWrite).unwrap();
        // SAFETY: the region's committed pages.
        unsafe { std::ptr::write_bytes(region.base() as *mut u8, 0x5a, size) };
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
        let texture = take(unsafe { f(d.as_raw(), region.base(), &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
        let (base, len) = (region.base(), size as u64);
        *crate::xs::fill::BETWEEN_PLAN_AND_UNTILE.lock().unwrap() = Some((
            base,
            Box::new(move || {
                let mut old = windows::Win32::System::Memory::PAGE_PROTECTION_FLAGS::default();
                // SAFETY: the test's own region, made unreadable as an unmap would.
                unsafe {
                    windows::Win32::System::Memory::VirtualProtect(
                        base as *const c_void,
                        len as usize,
                        windows::Win32::System::Memory::PAGE_NOACCESS,
                        &mut old,
                    )
                }
                .unwrap();
            }),
        ));
        let back = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(64 * 256), 0x400);
        #[repr(C)]
        struct Location {
            resource: *mut c_void,
            kind: u32,
            pad: u32,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        }
        run(&d, DIRECT, |l| {
            transition(l, &texture, 0x80, 0x800);
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(l.as_raw(), "CopyTextureRegion");
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: 64,
                    Height: 64,
                    Depth: 1,
                    RowPitch: 256,
                },
            };
            let src = Location { resource: texture.as_raw(), kind: 0, pad: 0, footprint: Default::default() };
            let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
            transition(l, &texture, 0x800, 0x80);
        });
        assert!(crate::xs::fill::BETWEEN_PLAN_AND_UNTILE.lock().unwrap().is_none(), "the fill ran between plan and untile");
        // SAFETY: a mapped readback buffer the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back), 64 * 256) };
        assert!(got.iter().all(|&b| b == 0), "the unreadable pages are filled as zeros");
        region.protect(0, size, xsemu_memory::Protect::ReadWrite).unwrap();
    }

    /// A volume placed on title memory (the console's 4 KiB standard swizzle, layout 261) is filled mip by mip, each
    /// depth slice from where the console's layout put its elements.
    #[test]
    fn a_volume_placed_on_title_memory_is_filled_slice_by_slice() {
        let Some(d) = title_device() else { return };
        let (w, h, depth) = (32u32, 16u32, 8u32);
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            DepthOrArraySize: depth as u16,
            Height: h,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            Layout: D3D12_TEXTURE_LAYOUT(261),
            ..target(w)
        };
        let surface = crate::xs::states::texture_surface(crate::xs::resource::console_desc(&desc)).unwrap();
        let size = (surface.size() as usize).next_multiple_of(0x10000);
        let mut region = xsemu_memory::Region::reserve(None, size, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, size, xsemu_memory::Protect::ReadWrite).unwrap();
        let tag = |x: u32, y: u32, z: u32| [x as u8, y as u8, z as u8, 0x5a];
        // SAFETY: the region's committed pages.
        let tiled = unsafe { std::slice::from_raw_parts_mut(region.base() as *mut u8, size) };
        for z in 0..depth {
            for y in 0..h {
                for x in 0..w {
                    let at = surface.element_offset(0, 0, x.into(), y, z, 0).unwrap().offset as usize;
                    tiled[at..at + 4].copy_from_slice(&tag(x, y, z));
                }
            }
        }
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own, in PIXEL_SHADER_RESOURCE.
        let texture = take(unsafe { f(d.as_raw(), region.base(), &desc, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
        let pitch = 256u32;
        let back = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(u64::from(pitch * h * depth)), 0x400);
        run(&d, DIRECT, |l| {
            transition(l, &texture, 0x80, 0x800);
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(l.as_raw(), "CopyTextureRegion");
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: w,
                    Height: h,
                    Depth: depth,
                    RowPitch: pitch,
                },
            };
            let src = Location { resource: texture.as_raw(), kind: 0, pad: 0, footprint: Default::default() };
            let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
            transition(l, &texture, 0x800, 0x80);
        });
        // SAFETY: a mapped readback buffer the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back), (pitch * h * depth) as usize) };
        for z in 0..depth {
            for y in 0..h {
                for x in 0..w {
                    let at = ((z * h + y) * pitch + x * 4) as usize;
                    assert_eq!(got[at..at + 4], tag(x, y, z), "({x}, {y}, {z})");
                }
            }
        }
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Places textures on watched title memory and copies their subresources back, for the fill tests.
    struct Placed {
        d: Unknown,
        region: xsemu_memory::Region,
        surface: crate::formats::xg_layout::Surface,
        back: Unknown,
    }

    #[repr(C)]
    struct Location {
        resource: *mut c_void,
        kind: u32,
        pad: u32,
        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    }

    impl Placed {
        fn new(d: Unknown, size: u32, mips: u16) -> Placed {
            use crate::formats::xg_layout::Desc;
            let console = Desc {
                dimension: 3,
                alignment: 0,
                width: size.into(),
                height: size,
                slices: 1,
                mips,
                format: 28,
                samples: 1,
                quality: 0,
                layout: 0,
                flags: 0,
            };
            let surface = crate::xs::states::texture_surface(console).unwrap();
            let bytes = (surface.size() as usize).next_multiple_of(0x10000);
            let mut region = xsemu_memory::Region::reserve(None, bytes, xsemu_telemetry::Owner::TitleGraphics).unwrap();
            region.commit(0, bytes, xsemu_memory::Protect::ReadWrite).unwrap();
            let back = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(u64::from(size) * u64::from(size) * 4), 0x400);
            Placed { d, region, surface, back }
        }

        fn desc(&self) -> D3D12_RESOURCE_DESC {
            let (w, h, _) = self.surface.plane().image_extent();
            D3D12_RESOURCE_DESC {
                Flags: D3D12_RESOURCE_FLAG_NONE,
                Width: w.into(),
                Height: h,
                MipLevels: self.surface.plane().mip_count() as u16,
                ..target(1)
            }
        }

        /// A texture over the whole region, in `PIXEL_SHADER_RESOURCE`.
        fn place(&self) -> Unknown {
            let f: unsafe extern "system" fn(
                *mut c_void,
                u64,
                *const D3D12_RESOURCE_DESC,
                u32,
                *const c_void,
                *const Guid,
                *mut *mut c_void,
            ) -> Hresult = call(self.d.as_raw(), "CreatePlacedResourceX");
            let mut out = std::ptr::null_mut();
            // SAFETY: CreatePlacedResourceX's shape, on memory we own.
            take(unsafe { f(self.d.as_raw(), self.region.base(), &self.desc(), 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out)
        }

        fn side(&self, mip: u32) -> u32 {
            self.surface.plane().image_extent().0 >> mip
        }

        /// Writes `v` into every element of `mip` at its console address, as the title would.
        fn write(&self, mip: u32, v: u8) {
            for y in 0..self.side(mip) {
                for x in 0..self.side(mip) {
                    let at = self.region.base() + self.surface.element_offset(0, mip, x.into(), y, 0, 0).unwrap().offset;
                    // SAFETY: the region's committed pages, watched by the Core: the first write to each faults once.
                    unsafe { std::ptr::write_volatile(at as *mut [u8; 4], [x as u8, y as u8, v, 0xa5]) };
                }
            }
        }

        /// Records a copy of `mip` of `texture` into the readback buffer, rows `side * 4` apart.
        fn copy(&self, l: &Unknown, texture: &Unknown, mip: u32) {
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(l.as_raw(), "CopyTextureRegion");
            let side = self.side(mip);
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: side,
                    Height: side,
                    Depth: 1,
                    RowPitch: (side * 4).max(256),
                },
            };
            let src = Location {
                resource: texture.as_raw(),
                kind: 0,
                pad: 0,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: mip.into(), ..Default::default() },
            };
            let dst = Location { resource: self.back.as_raw(), kind: 1, pad: 0, footprint };
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
        }

        /// Copies `mip` of `texture` back from `PIXEL_SHADER_RESOURCE` and checks every texel is write `v`.
        fn check(&self, texture: &Unknown, mip: u32, v: u8) {
            run(&self.d, DIRECT, |l| {
                transition(l, texture, 0x80, 0x800);
                self.copy(l, texture, mip);
                transition(l, texture, 0x800, 0x80);
            });
            self.check_back(mip, v);
        }

        fn check_back(&self, mip: u32, v: u8) {
            let side = self.side(mip) as usize;
            let pitch = (side * 4).max(256);
            // SAFETY: a mapped readback buffer the GPU is done with.
            let got = unsafe { std::slice::from_raw_parts(map(&self.back), pitch * side) };
            for y in 0..side {
                for x in 0..side {
                    let at = y * pitch + x * 4;
                    assert_eq!(got[at..at + 4], [x as u8, y as u8, v, 0xa5], "mip {mip}, write {v} at ({x}, {y})");
                }
            }
        }
    }

    /// A filled texture is filled again at the submit after the title writes its pages, from the
    /// state the title's submitted transitions left it in: here `COPY_SOURCE`, which the title then
    /// copies from without another transition. A second texture on the same pages is filled again
    /// too.
    #[test]
    fn a_filled_texture_is_filled_again_after_the_title_writes_it() {
        let Some(d) = title_device() else { return };
        let p = Placed::new(d.clone(), 64, 1);
        p.write(0, 1);
        let (texture, alias) = (p.place(), p.place());
        p.check(&texture, 0, 1);
        p.write(0, 2);
        p.check(&texture, 0, 2);
        p.check(&alias, 0, 2);
        run(&d, DIRECT, |l| transition(l, &texture, 0x80, 0x800));
        p.write(0, 3);
        run(&d, DIRECT, |l| {
            p.copy(l, &texture, 0);
            transition(l, &texture, 0x800, 0x80);
        });
        p.check_back(0, 3);
        drop((texture, alias));
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A submit on another device takes the process's write watch, and the title's device still fills its texture
    /// again from the pages written before.
    #[test]
    fn another_devices_submit_leaves_the_written_pages_to_each_device() {
        let Some(d) = title_device() else { return };
        let Some(other) = crate::xs::entry::tests::private_device() else { return };
        let p = Placed::new(d.clone(), 64, 1);
        p.write(0, 1);
        let texture = p.place();
        p.check(&texture, 0, 1);
        p.write(0, 2);
        run(&other, DIRECT, |_| {});
        p.check(&texture, 0, 2);
        drop(texture);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// `Map` of a filled texture's first subresource gives its title address, and the title's writes through it fill
    /// the host texture at the next submit. Its other subresources, a committed texture's, and a placed texture the Core
    /// can't untile (a depth format without the depth flag) can't be mapped.
    #[test]
    fn a_filled_texture_maps_to_its_title_memory() {
        let Some(d) = title_device() else { return };
        let p = Placed::new(d.clone(), 64, 2);
        p.write(0, 1);
        let texture = p.place();
        let f: unsafe extern "system" fn(*mut c_void, u32, *const c_void, *mut *mut c_void) -> Hresult = call(texture.as_raw(), "Map");
        let mut at = std::ptr::null_mut();
        // SAFETY: Map's shape.
        assert_eq!(unsafe { f(texture.as_raw(), 0, std::ptr::null(), &mut at) }, S_OK);
        assert_eq!(at as u64, p.region.base());
        p.check(&texture, 0, 1);
        p.write(0, 2);
        p.check(&texture, 0, 2);
        // SAFETY: as above.
        assert_eq!(unsafe { f(texture.as_raw(), 1, std::ptr::null(), &mut at) }, E_INVALIDARG, "mip 1");
        let committed = resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &p.desc(), 0x80);
        // SAFETY: as above.
        assert_eq!(unsafe { f(committed.as_raw(), 0, std::ptr::null(), &mut at) }, E_INVALIDARG, "VRAM only");
        let place: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let depth = D3D12_RESOURCE_DESC { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT, MipLevels: 1, ..p.desc() };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own.
        let unfilled = take(unsafe { place(d.as_raw(), p.region.base(), &depth, 0x80, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
        // SAFETY: as above.
        assert_eq!(unsafe { f(unfilled.as_raw(), 0, std::ptr::null(), &mut at) }, E_INVALIDARG, "a texture the untiler can't read");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Only the subresources whose pages the title wrote are filled again: here mip 1, while mip 0
    /// keeps what a GPU copy put there after the first fill.
    #[test]
    fn a_fill_after_a_write_copies_only_the_subresources_written() {
        let Some(d) = title_device() else { return };
        let p = Placed::new(d.clone(), 256, 2);
        p.write(0, 1);
        p.write(1, 1);
        let texture = p.place();
        p.check(&texture, 1, 1);
        let up = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(1024 * 256), 0xac3);
        // SAFETY: a mapped upload buffer, as wide as mip 0's rows.
        let rows = unsafe { std::slice::from_raw_parts_mut(map(&up).cast::<[u8; 4]>(), 256 * 256) };
        for (i, px) in rows.iter_mut().enumerate() {
            *px = [(i % 256) as u8, (i / 256) as u8, 9, 0xa5];
        }
        run(&d, DIRECT, |l| {
            transition(l, &texture, 0x80, 0x400);
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(l.as_raw(), "CopyTextureRegion");
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: 256,
                    Height: 256,
                    Depth: 1,
                    RowPitch: 1024,
                },
            };
            let src = Location { resource: up.as_raw(), kind: 1, pad: 0, footprint };
            let dst = Location { resource: texture.as_raw(), kind: 0, pad: 0, footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default() };
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null()) };
            transition(l, &texture, 0x400, 0x80);
        });
        p.write(1, 2);
        p.check(&texture, 1, 2);
        p.check(&texture, 0, 9);
        drop(texture);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    #[test]
    fn a_buffer_placed_on_title_memory_is_that_memory() {
        let Some(d) = title_device() else { return };
        let mut region = xsemu_memory::Region::reserve(None, 0x10000, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, 0x10000, xsemu_memory::Protect::ReadWrite).unwrap();
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own.
        let hr = unsafe { f(d.as_raw(), region.base() + 0x1000, &buffer(0x1000), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
        if hr == 0x8000_4001_u32 as i32 {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        }
        let placed = take(hr, out);
        assert_eq!(gpu_address(&placed), region.base() + 0x1000);
        let up = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(0x1000), 0xac3);
        // SAFETY: a mapped upload buffer.
        unsafe { std::ptr::write_bytes(map(&up), 0x5a, 0x1000) };
        run(&d, DMA, |l| copy_buffer(l, &placed, &up, 0x1000));
        // SAFETY: the region's committed pages.
        let got = unsafe { std::slice::from_raw_parts((region.base() + 0x1000) as *const u8, 0x1000) };
        assert!(got.iter().all(|&b| b == 0x5a));
    }

    /// A buffer placed on title memory has no host buffer of its own until a command needs one: a copy into it goes to
    /// the chunk's buffer at its offset, and a transition that changes its host state places its own buffer, after which
    /// copies use that one. Both land in the title's memory.
    #[test]
    fn a_buffer_placed_on_title_memory_gets_a_host_buffer_of_its_own_only_when_a_transition_needs_one() {
        let Some(d) = title_device() else { return };
        let mut region = xsemu_memory::Region::reserve(None, 0x10000, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, 0x10000, xsemu_memory::Protect::ReadWrite).unwrap();
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own.
        let hr = unsafe { f(d.as_raw(), region.base() + 0x1100, &buffer(0x1000), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
        if hr == 0x8000_4001_u32 as i32 {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        }
        let placed = take(hr, out);
        // SAFETY: one of ours.
        let res = &unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(placed.as_raw()) }.unwrap().inner;
        let up = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(0x1000), 0xac3);
        // SAFETY: the region's committed pages.
        let got = || unsafe { std::slice::from_raw_parts((region.base() + 0x1100) as *const u8, 0x1000) }.to_vec();
        // SAFETY: a mapped upload buffer.
        unsafe { std::ptr::write_bytes(map(&up), 0x5a, 0x1000) };
        run(&d, DMA, |l| copy_buffer(l, &placed, &up, 0x1000));
        assert!(got().iter().all(|&b| b == 0x5a), "the copy through the chunk's buffer lands");
        assert!(res.shared().is_some(), "a copy needs no host buffer of its own");
        // SAFETY: a mapped upload buffer.
        unsafe { std::ptr::write_bytes(map(&up), 0xa5, 0x1000) };
        run(&d, DMA, |l| {
            transition(l, &placed, 0x400, 0x800);
            transition(l, &placed, 0x800, 0x400);
            copy_buffer(l, &placed, &up, 0x1000);
        });
        assert!(res.shared().is_none(), "a transition places its own");
        assert!(got().iter().all(|&b| b == 0xa5), "the copy through its own buffer lands");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Opening an allocation as a heap pins its pages: the host won't change their protection any
    /// more, so write tracking can't arm them, but an allocation reserved with write watching
    /// still records the CPU's writes to them. Pinning records every page as written once.
    #[test]
    fn title_memory_opened_as_a_heap_keeps_its_protection_and_records_writes() {
        use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READONLY, VirtualProtect};
        let Some(d) = title_device() else { return };
        let mut region = xsemu_memory::Region::reserve_watched(None, 0x10000, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, 0x10000, xsemu_memory::Protect::ReadWrite).unwrap();
        region.take_written(&mut Vec::new()).unwrap();
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own.
        let hr = unsafe { f(d.as_raw(), region.base() + 0x1000, &buffer(0x1000), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
        if hr == 0x8000_4001_u32 as i32 {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        }
        let _placed = take(hr, out);
        let mut written = Vec::new();
        region.take_written(&mut written).unwrap();
        assert_eq!(written.len(), 16, "pinning counts as writing every page");
        let mut was = PAGE_PROTECTION_FLAGS::default();
        // SAFETY: one committed page of the region.
        let protected = unsafe { VirtualProtect((region.base() + 0x3000) as *const c_void, 0x1000, PAGE_READONLY, &mut was) };
        assert!(protected.is_err(), "the host still changes a pinned page's protection");
        // SAFETY: a committed, writable page of the region.
        unsafe { ((region.base() + 0x5008) as *mut u8).write_volatile(1) };
        written.clear();
        region.take_written(&mut written).unwrap();
        assert_eq!(written, [region.base() + 0x5000], "the write is recorded");
    }

    /// A buffer placed on title memory the title hasn't mapped all of is made anyway, and its bytes are the pages mapped
    /// under it when a command reaches them: copies into the mapped part land, a copy over a page with nothing mapped
    /// is dropped, and once a page is mapped again elsewhere in the section, the copy lands in the section's new bytes.
    #[test]
    fn a_buffer_placed_on_title_memory_not_all_mapped_follows_its_mapping() {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::*;
        use windows::Win32::System::Threading::GetCurrentProcess;
        use xsemu_memory::sections::{self, Section};

        let Some(d) = title_device() else { return };
        const PIECE: usize = 0x10_0000;
        const TOTAL: usize = 4 * PIECE;
        // SAFETY: a pagefile section and a placeholder split in four, all ours.
        let (section, base) = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE | SEC_COMMIT, 0, TOTAL as u32, None).unwrap();
            let base = VirtualAlloc2(None, None, TOTAL, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS.0, None);
            assert!(!base.is_null());
            for i in 0..3 {
                VirtualFree(base.add(i * PIECE), PIECE, VIRTUAL_FREE_TYPE(MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER.0)).unwrap();
            }
            (section, base as u64)
        };
        let s = Section { id: base, handle: section.0 as isize, size: TOTAL as u64 };
        let piece = |i: usize| base + (i * PIECE) as u64;
        let view = |i: usize, offset: usize| {
            // SAFETY: the section's bytes from `offset` over placeholder piece `i`, ours.
            let v = unsafe {
                MapViewOfFile3(
                    section,
                    None,
                    Some(piece(i) as *const c_void),
                    offset as u64,
                    PIECE,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE.0,
                    None,
                )
            };
            assert_eq!(v.Value as u64, piece(i));
            assert!(sections::insert(piece(i), PIECE as u64, s, offset as u64));
        };
        let unview = |i: usize| {
            sections::remove(piece(i), PIECE as u64);
            let at = MEMORY_MAPPED_VIEW_ADDRESS { Value: piece(i) as *mut c_void };
            // SAFETY: our view, put back as a placeholder.
            unmap_retrying(|| unsafe { UnmapViewOfFile2(GetCurrentProcess(), at, MEM_PRESERVE_PLACEHOLDER) });
        };
        view(0, 0);
        view(1, PIECE);
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, over the first piece, all mapped.
        let hr = unsafe { f(d.as_raw(), base, &buffer(PIECE as u64), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
        if hr == 0x8000_4001_u32 as i32 {
            skip("this host's D3D12 cannot open a section as a heap");
        } else {
            drop(take(hr, out));
            let mut out = std::ptr::null_mut();
            // SAFETY: as above, over four pieces, two of them mapped.
            let hr = unsafe { f(d.as_raw(), base, &buffer(TOTAL as u64), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
            let placed = take(hr, out);
            assert_eq!(gpu_address(&placed), base);
            let up = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(TOTAL as u64), 0xac3);
            let fill = |byte: u8| {
                // SAFETY: a mapped upload buffer.
                unsafe { std::ptr::write_bytes(map(&up), byte, TOTAL) };
            };
            let copy = |at: usize, bytes: usize| {
                run(&d, DMA, |l| {
                    let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) =
                        call(l.as_raw(), "CopyBufferRegion");
                    // SAFETY: CopyBufferRegion's shape.
                    unsafe { f(l.as_raw(), placed.as_raw(), at as u64, up.as_raw(), 0, bytes as u64) };
                });
            };
            // SAFETY: reads of mapped views.
            let bytes_at = |address: u64| unsafe { std::slice::from_raw_parts(address as *const u8, PIECE) }.to_vec();
            fill(0x5a);
            copy(0, 2 * PIECE);
            assert!(bytes_at(piece(0)).iter().chain(&bytes_at(piece(1))).all(|&b| b == 0x5a), "the mapped part, across both views");
            fill(0x11);
            copy(PIECE, 2 * PIECE);
            assert!(bytes_at(piece(1)).iter().all(|&b| b == 0x5a), "a copy reaching a page with nothing mapped is dropped");

            view(2, 2 * PIECE);
            copy(PIECE, 2 * PIECE);
            assert!(bytes_at(piece(1)).iter().chain(&bytes_at(piece(2))).all(|&b| b == 0x11), "the page mapped since");
            let directory = super::bindless_of(&d);
            // The page's place in the window it's reached through: the open window holding its bytes.
            let dev = &crate::xs::entry::device().unwrap().inner;
            let into = |at: u64| dev.chunks.open(&dev.gpu.device, &dev.bindless, at, PIECE as u64).unwrap().1;
            assert_eq!(u64::from(directory.lookup(piece(1)).offset), into(piece(1)), "shaders reach the page's section bytes");

            unview(1);
            view(1, 3 * PIECE);
            view(3, 3 * PIECE);
            fill(0x77);
            copy(PIECE, PIECE);
            assert!(bytes_at(piece(3)).iter().all(|&b| b == 0x77), "the copy lands in the section bytes mapped there now");
            assert!(bytes_at(piece(2)).iter().all(|&b| b == 0x11), "and nowhere else");
            assert_eq!(u64::from(directory.lookup(piece(1)).offset), into(piece(1)), "and shaders reach the bytes mapped there now");
            drop(placed);
            crate::xs::entry::tests::assert_no_debug_errors();
        }
        for i in 0..4 {
            if sections::views(piece(i), PIECE as u64).is_some() {
                unview(i);
            }
        }
        // SAFETY: our section and placeholder pieces, which nothing uses any more.
        unsafe {
            CloseHandle(section).unwrap();
            for i in 0..4 {
                let _ = VirtualFree(piece(i) as *mut c_void, 0, MEM_RELEASE);
            }
        }
    }

    /// A buffer placed on title memory all mapped, whose pages the title then remaps, one to other bytes and one to
    /// nothing: it follows its mapping, and the directory points translated shaders at the bytes mapped there now and
    /// at nothing where nothing is, also once bytes it left are mapped back.
    #[test]
    fn a_buffer_remapped_under_points_the_directory_at_its_pages_now() {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::*;
        use windows::Win32::System::Threading::GetCurrentProcess;
        use xsemu_memory::sections::{self, Section};

        let Some(d) = title_device() else { return };
        const PIECE: usize = 0x10_0000;
        const TOTAL: usize = 3 * PIECE;
        // SAFETY: a pagefile section and a placeholder split in three, all ours.
        let (section, base) = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE | SEC_COMMIT, 0, TOTAL as u32, None).unwrap();
            let base = VirtualAlloc2(None, None, TOTAL, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS.0, None);
            assert!(!base.is_null());
            for i in 0..2 {
                VirtualFree(base.add(i * PIECE), PIECE, VIRTUAL_FREE_TYPE(MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER.0)).unwrap();
            }
            (section, base as u64)
        };
        let s = Section { id: base, handle: section.0 as isize, size: TOTAL as u64 };
        let piece = |i: usize| base + (i * PIECE) as u64;
        let view = |i: usize, offset: usize| {
            // SAFETY: the section's bytes from `offset` over placeholder piece `i`, ours.
            let v = unsafe {
                MapViewOfFile3(
                    section,
                    None,
                    Some(piece(i) as *const c_void),
                    offset as u64,
                    PIECE,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE.0,
                    None,
                )
            };
            assert_eq!(v.Value as u64, piece(i));
            assert!(sections::insert(piece(i), PIECE as u64, s, offset as u64));
        };
        let unview = |i: usize| {
            sections::remove(piece(i), PIECE as u64);
            let at = MEMORY_MAPPED_VIEW_ADDRESS { Value: piece(i) as *mut c_void };
            // SAFETY: our view, put back as a placeholder.
            unmap_retrying(|| unsafe { UnmapViewOfFile2(GetCurrentProcess(), at, MEM_PRESERVE_PLACEHOLDER) });
        };
        view(0, 0);
        view(1, PIECE);
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, over two pieces, both mapped.
        let hr = unsafe { f(d.as_raw(), base, &buffer(2 * PIECE as u64), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
        if hr == 0x8000_4001_u32 as i32 {
            skip("this host's D3D12 cannot open a section as a heap");
        } else {
            let placed = take(hr, out);
            // SAFETY: a live resource of ours.
            let buffer = unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(placed.as_raw()) }.unwrap();
            assert!(buffer.inner.whole(), "one host buffer while its pages stay");
            let directory = super::bindless_of(&d);
            let dev = &crate::xs::entry::device().unwrap().inner;
            let into = |at: u64| dev.chunks.open(&dev.gpu.device, &dev.bindless, at, PIECE as u64).unwrap().1;

            unview(0);
            view(0, 2 * PIECE);
            unview(1);
            crate::xs::resource::remapped_under(base, 2 * PIECE as u64);
            assert!(!buffer.inner.whole(), "it follows its mapping");
            assert_eq!(u64::from(directory.lookup(piece(0)).offset), into(piece(0)), "shaders reach the bytes mapped there now");
            assert_eq!(directory.lookup(piece(1)), crate::xs::bindless::Entry::UNMAPPED, "and nothing where nothing is");

            unview(0);
            view(0, 0);
            crate::xs::resource::remapped_under(base, PIECE as u64);
            assert_eq!(u64::from(directory.lookup(piece(0)).offset), into(piece(0)), "and the bytes mapped back where they were");
            let runs = buffer.inner.hosts().len();
            for offset in [2 * PIECE, 0] {
                unview(0);
                view(0, offset);
                crate::xs::resource::remapped_under(base, PIECE as u64);
                assert_eq!(u64::from(directory.lookup(piece(0)).offset), into(piece(0)), "each time");
            }
            assert_eq!(buffer.inner.hosts().len(), runs, "one run per mapping it has had, not one per remap");
            drop(placed);
            crate::xs::entry::tests::assert_no_debug_errors();
        }
        for i in 0..3 {
            if sections::views(piece(i), PIECE as u64).is_some() {
                unview(i);
            }
        }
        // SAFETY: our section and placeholder pieces, which nothing uses any more.
        unsafe {
            CloseHandle(section).unwrap();
            for i in 0..3 {
                let _ = VirtualFree(piece(i) as *mut c_void, 0, MEM_RELEASE);
            }
        }
    }

    /// A placed raw buffer view of title memory makes no resource: it keeps the pages under it in the directory, each
    /// once however many views name it, past any resource placed there and gone, and they follow their mapping: a
    /// queue's remap to other bytes or to nothing, and xmem mapping bytes where nothing was when the view was made.
    #[test]
    fn a_raw_buffer_view_holds_its_pages_with_no_resource_and_they_follow_their_mapping() {
        use crate::xs::bindless::Entry;
        use crate::xs::device::PlacedRaw;
        use crate::xs::views::UavDesc;
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::*;
        use windows::Win32::System::Threading::GetCurrentProcess;
        use xsemu_memory::sections::{self, Section};

        let Some(d) = title_device() else { return };
        const PIECE: usize = 0x10_0000;
        const TOTAL: usize = 3 * PIECE;
        // SAFETY: a pagefile section and a placeholder split in three, all ours.
        let (section, base) = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE | SEC_COMMIT, 0, TOTAL as u32, None).unwrap();
            let base = VirtualAlloc2(None, None, TOTAL, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS.0, None);
            assert!(!base.is_null());
            for i in 0..2 {
                VirtualFree(base.add(i * PIECE), PIECE, VIRTUAL_FREE_TYPE(MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER.0)).unwrap();
            }
            (section, base as u64)
        };
        let s = Section { id: base, handle: section.0 as isize, size: TOTAL as u64 };
        let piece = |i: usize| base + (i * PIECE) as u64;
        let view = |i: usize, offset: usize| {
            // SAFETY: the section's bytes from `offset` over placeholder piece `i`, ours.
            let v = unsafe {
                MapViewOfFile3(
                    section,
                    None,
                    Some(piece(i) as *const c_void),
                    offset as u64,
                    PIECE,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE.0,
                    None,
                )
            };
            assert_eq!(v.Value as u64, piece(i));
            assert!(sections::insert(piece(i), PIECE as u64, s, offset as u64));
        };
        let unview = |i: usize| {
            sections::remove(piece(i), PIECE as u64);
            let at = MEMORY_MAPPED_VIEW_ADDRESS { Value: piece(i) as *mut c_void };
            // SAFETY: our view, put back as a placeholder.
            unmap_retrying(|| unsafe { UnmapViewOfFile2(GetCurrentProcess(), at, MEM_PRESERVE_PLACEHOLDER) });
        };
        view(0, 0);
        view(1, PIECE);
        let (_heap, slot) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1);
        let place_raw: unsafe extern "system" fn(*mut c_void, *const D3D12_RESOURCE_DESC, *const PlacedRaw<UavDesc>, u64) =
            call(d.as_raw(), "CreatePlacedRawUnorderedAccessViewX");
        let raw_view = |address: u64, width: u64| {
            let v = PlacedRaw { view: UavDesc { format: 39, dimension: 1, view: [0, 0, 64, 0, 0, 0, 1, 0] }, address };
            // SAFETY: the method's shape, into the heap's descriptor.
            unsafe { place_raw(d.as_raw(), &buffer_uav(width), &v, slot) };
        };
        // SAFETY: the title device is ours.
        let dev = &unsafe { crate::xs::com::downcast::<crate::xs::device::Device>(d.as_raw()) }.unwrap().inner;
        let directory = super::bindless_of(&d);
        let into = |at: u64| dev.chunks.open(&dev.gpu.device, &dev.bindless, at, PIECE as u64).unwrap().1;
        let follow = |at: u64, len: u64| {
            let _remapping = crate::xs::resource::remapping();
            dev.chunks.follow_raw(&dev.gpu.device, &dev.bindless, at, at + len);
        };
        let refused = crate::xs::failures::count_here(crate::xs::resource::RAW_PAGE_SITE, crate::xs::com::E_NOTIMPL);
        raw_view(base + 0x100, 2 * PIECE as u64 - 0x200);
        if crate::xs::failures::count_here(crate::xs::resource::RAW_PAGE_SITE, crate::xs::com::E_NOTIMPL) > refused {
            skip("this host's D3D12 cannot open a section as a heap");
        } else {
            assert!(crate::xs::resource::buffer_at(base + 0x100).is_none(), "no resource behind the view");
            for i in 0..2 {
                assert_eq!(u64::from(directory.lookup(piece(i)).offset), into(piece(i)), "piece {i}'s pages are in the directory");
            }
            raw_view(base + PIECE as u64, 0x100);

            let f: unsafe extern "system" fn(
                *mut c_void,
                u64,
                *const D3D12_RESOURCE_DESC,
                u32,
                *const c_void,
                *const Guid,
                *mut *mut c_void,
            ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
            let mut out = std::ptr::null_mut();
            // SAFETY: CreatePlacedResourceX's shape, over the second piece.
            let placed =
                take(unsafe { f(d.as_raw(), piece(1), &buffer(PIECE as u64), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) }, out);
            drop(placed);
            assert_eq!(u64::from(directory.lookup(piece(1)).offset), into(piece(1)), "a resource placed there and gone leaves them");

            unview(0);
            view(0, 2 * PIECE);
            follow(piece(0), PIECE as u64);
            assert_eq!(u64::from(directory.lookup(piece(0)).offset), into(piece(0)), "a remap points them at the bytes mapped there now");
            unview(1);
            follow(piece(1), PIECE as u64);
            assert_eq!(directory.lookup(piece(1)), Entry::UNMAPPED, "and at nothing where nothing is: each view held a page once");

            raw_view(piece(2), PIECE as u64);
            assert_eq!(directory.lookup(piece(2)), Entry::UNMAPPED, "a page with nothing mapped is out");
            view(2, PIECE);
            dev.chunks.follow_raw_changes(&dev.gpu.device, &dev.bindless);
            assert_eq!(u64::from(directory.lookup(piece(2)).offset), into(piece(2)), "until bytes are mapped there");
            crate::xs::entry::tests::assert_no_debug_errors();
        }
        for i in 0..3 {
            if sections::views(piece(i), PIECE as u64).is_some() {
                unview(i);
            }
        }
        follow(base, TOTAL as u64);
        // SAFETY: our section and placeholder pieces, which nothing uses any more.
        unsafe {
            CloseHandle(section).unwrap();
            for i in 0..3 {
                let _ = VirtualFree(piece(i) as *mut c_void, 0, MEM_RELEASE);
            }
        }
    }

    #[test]
    fn a_buffer_placed_across_views_of_one_section_is_that_memory() {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::*;
        use xsemu_memory::sections::{self, Section};

        let Some(d) = title_device() else { return };
        const PIECE: usize = 0x10_0000;
        const TOTAL: usize = 4 * PIECE;
        // SAFETY: a pagefile section, a placeholder split in four and the section's views over it,
        // all ours.
        let (section, base) = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE | SEC_COMMIT, 0, TOTAL as u32, None).unwrap();
            let base = VirtualAlloc2(None, None, TOTAL, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS.0, None);
            assert!(!base.is_null());
            for i in 0..3 {
                VirtualFree(base.add(i * PIECE), PIECE, VIRTUAL_FREE_TYPE(MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER.0)).unwrap();
            }
            for i in 0..4 {
                let at = base.add(i * PIECE);
                let view =
                    MapViewOfFile3(section, None, Some(at), (i * PIECE) as u64, PIECE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE.0, None);
                assert_eq!(view.Value, at);
            }
            (section, base as u64)
        };
        let s = Section { id: base, handle: section.0 as isize, size: TOTAL as u64 };
        for i in 0..4 {
            assert!(sections::insert(base + (i * PIECE) as u64, PIECE as u64, s, (i * PIECE) as u64));
        }
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let (at, width) = (base + (PIECE / 2) as u64, 2 * PIECE);
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own, across three views.
        let hr = unsafe { f(d.as_raw(), at, &buffer(width as u64), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
        if hr == 0x8000_4001_u32 as i32 {
            skip("this host's D3D12 cannot open a section's view as a heap");
        } else {
            let placed = take(hr, out);
            assert_eq!(gpu_address(&placed), at);
            let up = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(width as u64), 0xac3);
            // SAFETY: a mapped upload buffer.
            unsafe { std::ptr::write_bytes(map(&up), 0x5a, width) };
            run(&d, DMA, |l| copy_buffer(l, &placed, &up, width as u64));
            // SAFETY: the views' pages.
            let got = unsafe { std::slice::from_raw_parts(at as *const u8, width) };
            assert!(got.iter().all(|&b| b == 0x5a), "the copy landed in the views, across their boundaries");

            let b = super::bindless_of(&d);
            let mut out = std::ptr::null_mut();
            // SAFETY: as above: a second buffer on the first one's last page and the next.
            let hr =
                unsafe { f(d.as_raw(), base + 2 * PIECE as u64, &buffer(PIECE as u64), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
            let alias = take(hr, out);
            let shared = at + width as u64 - 0x1_0000;
            let entry = b.lookup(shared);
            assert_ne!(entry.srv, crate::xs::bindless::NONE);
            drop(placed);
            assert_eq!(b.lookup(shared), entry, "a page another live buffer holds stays in the directory");
            assert_eq!(b.lookup(at).srv, crate::xs::bindless::NONE, "a page only the dropped buffer held goes");
            drop(alias);
            assert_eq!(b.lookup(shared).srv, crate::xs::bindless::NONE);
        }
        sections::remove(base, TOTAL as u64);
        // SAFETY: our views and section, which nothing uses any more.
        unsafe {
            for i in 0..4 {
                let at = MEMORY_MAPPED_VIEW_ADDRESS { Value: (base as usize + i * PIECE) as *mut c_void };
                super::unmap_retrying(|| {
                    UnmapViewOfFile2(windows::Win32::System::Threading::GetCurrentProcess(), at, UNMAP_VIEW_OF_FILE_FLAGS(0))
                });
            }
            CloseHandle(section).unwrap();
        }
    }

    #[test]
    fn a_buffer_on_a_section_mapped_out_of_order_is_one_host_buffer_per_run() {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::*;
        use xsemu_memory::sections::{self, Section};

        let Some(d) = title_device() else { return };
        const PIECE: usize = 0x10_0000;
        const TOTAL: usize = 4 * PIECE;
        let order = [2usize, 3, 0, 1];
        // SAFETY: a pagefile section, a placeholder split in four and the section's views over it
        // out of order, all ours.
        let (section, base) = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE | SEC_COMMIT, 0, TOTAL as u32, None).unwrap();
            let base = VirtualAlloc2(None, None, TOTAL, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS.0, None);
            assert!(!base.is_null());
            for i in 0..3 {
                VirtualFree(base.add(i * PIECE), PIECE, VIRTUAL_FREE_TYPE(MEM_RELEASE.0 | MEM_PRESERVE_PLACEHOLDER.0)).unwrap();
            }
            for (i, &o) in order.iter().enumerate() {
                let at = base.add(i * PIECE);
                let view =
                    MapViewOfFile3(section, None, Some(at), (o * PIECE) as u64, PIECE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE.0, None);
                assert_eq!(view.Value, at);
            }
            (section, base as u64)
        };
        let s = Section { id: base, handle: section.0 as isize, size: TOTAL as u64 };
        for (i, &o) in order.iter().enumerate() {
            assert!(sections::insert(base + (i * PIECE) as u64, PIECE as u64, s, (o * PIECE) as u64));
        }
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        // Views 0 and 1 continue each other in the section (offsets 2 and 3), view 2 jumps back to
        // offset 0: two runs.
        let (at, width) = (base + (PIECE / 2) as u64, 2 * PIECE);
        let mut out = std::ptr::null_mut();
        // SAFETY: CreatePlacedResourceX's shape, on memory we own.
        let hr = unsafe { f(d.as_raw(), at, &buffer(width as u64), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
        if hr == 0x8000_4001_u32 as i32 {
            skip("this host's D3D12 cannot open a section's view as a heap");
        } else {
            let placed = take(hr, out);
            assert_eq!(gpu_address(&placed), at);
            let b = super::bindless_of(&d);
            for page in [at, base + 2 * PIECE as u64] {
                assert_ne!(b.lookup(page).srv, crate::xs::bindless::NONE, "every run's pages are in the directory");
            }
            let up = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(width as u64), 0xac3);
            // SAFETY: a mapped upload buffer.
            let bytes = unsafe { std::slice::from_raw_parts_mut(map(&up), width) };
            for (i, x) in bytes.iter_mut().enumerate() {
                *x = (i / 0x1_0000) as u8 ^ 0x5a;
            }
            run(&d, DMA, |l| copy_buffer(l, &placed, &up, width as u64));
            // SAFETY: the views' pages.
            let got = unsafe { std::slice::from_raw_parts(at as *const u8, width) };
            let wrong = got.iter().enumerate().filter(|&(i, &x)| x != (i / 0x1_0000) as u8 ^ 0x5a).count();
            assert_eq!(wrong, 0, "the copy landed run by run at the title's addresses");

            let back = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(width as u64), 0x400);
            run(&d, DMA, |l| {
                transition(l, &placed, 0x400, 0x800);
                copy_buffer(l, &back, &placed, width as u64);
            });
            // SAFETY: a mapped readback buffer the GPU is done with.
            let read = unsafe { std::slice::from_raw_parts(map(&back), width) };
            assert_eq!(read, got, "and comes back the same way");

            // A fill and a memory copy across the runs' boundary land on both sides of it, the fill
            // in phase though the boundary falls mid-value.
            let edge = base + 2 * PIECE as u64;
            let src = gpu_address(&up);
            run(&d, DIRECT, |l| {
                transition(l, &placed, 0x800, 0x400);
                let fill: unsafe extern "system" fn(*mut c_void, u64, u64, *const [u32; 4], u32) =
                    call(l.as_raw(), "FillMemoryWith128BitValueX");
                let copy: unsafe extern "system" fn(*mut c_void, u64, u64, u64, u32) = call(l.as_raw(), "CopyMemoryToMemoryX");
                // SAFETY: the methods' shapes, within the placed buffer and our upload buffer.
                unsafe {
                    copy(l.as_raw(), edge - 0x800, src + 0x1_0000, 0x1000, 0);
                    fill(l.as_raw(), edge - 0x104, 0x210, &[1, 2, 3, 4], 0);
                }
            });
            // SAFETY: the views' pages.
            let word = |a: u64| unsafe { (a as *const u32).read_volatile() };
            for k in 0..0x210 / 4 {
                assert_eq!(word(edge - 0x104 + 4 * k), [1, 2, 3, 4][k as usize % 4], "fill word {k}");
            }
            // SAFETY: as above.
            let bytes = |a: u64, n: u64| unsafe { std::slice::from_raw_parts(a as *const u8, n as usize) };
            assert!(bytes(edge - 0x800, 0x800 - 0x104).iter().all(|&b| b == 1 ^ 0x5a), "the copy before the fill");
            assert!(bytes(edge + 0x10c, 0x800 - 0x10c).iter().all(|&b| b == 1 ^ 0x5a), "the copy after it");

            // Indirect arguments across the runs' boundary are copied into one buffer first, in order, from the state
            // the list's own transition left them in while another list records a different one, and an argument range
            // inside one run is read where it lies.
            let indirect = (PIECE as u64 + PIECE as u64 / 2) - 12;
            let readback = resources::committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
            let readback_host = super::host_resource(&readback);
            let other_allocator = super::allocator(&d, DIRECT);
            let other = super::list(&d, DIRECT, &other_allocator);
            run(&d, DIRECT, |l| {
                transition(l, &placed, 0x400, 0x200);
                transition(&other, &placed, 0x200, 0x8);
                // SAFETY: a live list of ours.
                let rec = unsafe { crate::xs::list::recorder(l.as_raw()) }.unwrap();
                let across = crate::xs::draw::Source::of(rec, placed.as_raw(), indirect, 24).unwrap();
                assert!(matches!(across, crate::xs::draw::Source::Gathered { .. }), "two runs' bytes are gathered");
                let inside = crate::xs::draw::Source::of(rec, placed.as_raw(), indirect - 0x100, 24).unwrap();
                assert!(matches!(inside, crate::xs::draw::Source::Direct(..)), "one run's bytes are read in place");
                rec.record_holding([], |hl| {
                    let (b, b_at) = across.record(hl);
                    // SAFETY: a recording host list and live buffers.
                    unsafe {
                        hl.ResourceBarrier(&[crate::d3d::transition(
                            &b,
                            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )]);
                        hl.CopyBufferRegion(&readback_host, 0, &b, b_at, 24);
                    }
                });
                transition(l, &placed, 0x200, 0x400);
            });
            assert_eq!(super::close(&other), S_OK);
            // SAFETY: a mapped readback buffer the GPU is done with.
            let gathered = unsafe { std::slice::from_raw_parts(map(&readback), 24) };
            assert_eq!(gathered, bytes(edge - 12, 24), "the gathered arguments are the title's bytes");

            // A texture copy's footprint or a query resolve that crosses from the first run into the second fails by
            // name and is counted. A buffer view that does is read by address, page by page, and fails nothing.
            use crate::xs::com::E_NOTIMPL;
            use crate::xs::failures::count_here as count;
            const VIEW: &str =
                "ID3D12Device::CreateShaderResourceView/CreateUnorderedAccessView (a buffer view across runs of title memory)";
            const COPY: &str = "ID3D12GraphicsCommandList::CopyTextureRegion (a footprint across runs of title memory)";
            const RESOLVE: &str = "ID3D12GraphicsCommandList::ResolveQueryData (results across runs of title memory)";
            let before = [VIEW, COPY, RESOLVE].map(|s| count(s, E_NOTIMPL));
            let boundary = (PIECE + PIECE / 2) as u64;

            let (_heap, slots) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1);
            let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const crate::xs::views::SrvDesc, u64) =
                call(d.as_raw(), "CreateShaderResourceView");
            let first = (boundary / 4 - 64) as u32;
            let crossing = crate::xs::views::SrvDesc { format: 41, dimension: 1, mapping: 0x1688, _pad: 0, view: [first, 0, 128, 0, 0, 0] };
            // SAFETY: the method's shape, on the heap's one slot.
            unsafe { srv(d.as_raw(), placed.as_raw(), &crossing, slots) };
            run(&d, DIRECT, |_| {});

            let texture = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(64), 0);
            let make: Create3 = call(d.as_raw(), "CreateQueryHeap");
            let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 1 };
            let mut out = std::ptr::null_mut();
            // SAFETY: CreateQueryHeap's shape.
            let queries = take(unsafe { make(d.as_raw(), (&raw const desc).cast(), &crate::xs::abi::IID_QUERY_HEAP, &mut out) }, out);
            run(&d, DIRECT, |l| {
                #[repr(C)]
                struct Location {
                    resource: *mut c_void,
                    kind: u32,
                    pad: u32,
                    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
                }
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: boundary - 512,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: 64,
                        Height: 4,
                        Depth: 1,
                        RowPitch: 256,
                    },
                };
                let dst = Location { resource: placed.as_raw(), kind: 1, pad: 0, footprint };
                let src = Location { resource: texture.as_raw(), kind: 0, pad: 0, footprint: Default::default() };
                let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                    call(l.as_raw(), "CopyTextureRegion");
                let resolve: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *mut c_void, u64) =
                    call(l.as_raw(), "ResolveQueryData");
                let timestamp = D3D12_QUERY_TYPE_TIMESTAMP.0 as u32;
                // SAFETY: the methods' shapes, on our resources.
                unsafe {
                    copy(l.as_raw(), &dst, 0, 0, 0, &src, std::ptr::null());
                    resolve(l.as_raw(), queries.as_raw(), timestamp, 0, 2, placed.as_raw(), boundary - 8);
                }
            });
            let after = [VIEW, COPY, RESOLVE].map(|s| count(s, E_NOTIMPL));
            assert_eq!(after[0], before[0], "a buffer view across runs isn't mirrored");
            assert!(before[1..].iter().zip(&after[1..]).all(|(b, a)| a > b), "each crossing failed by name: {before:?} -> {after:?}");
            drop(placed);
            assert_eq!(b.lookup(at).srv, crate::xs::bindless::NONE);
        }
        sections::remove(base, TOTAL as u64);
        // SAFETY: our views and section, which nothing uses any more.
        unsafe {
            for i in 0..4 {
                let at = MEMORY_MAPPED_VIEW_ADDRESS { Value: (base as usize + i * PIECE) as *mut c_void };
                super::unmap_retrying(|| {
                    UnmapViewOfFile2(windows::Win32::System::Threading::GetCurrentProcess(), at, UNMAP_VIEW_OF_FILE_FLAGS(0))
                });
            }
            CloseHandle(section).unwrap();
        }
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A host render target and an RTV for it, for the presenter's side.
    fn host_target(device: &ID3D12Device, w: u32, h: u32) -> (ID3D12Resource, ID3D12DescriptorHeap) {
        let desc = D3D12_RESOURCE_DESC { Width: u64::from(w), Height: h, ..target(1) };
        let mut r: Option<ID3D12Resource> = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        // SAFETY: valid descriptions; the out pointers are ours.
        unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut r).unwrap();
            let rtvs: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let r = r.unwrap();
            device.CreateRenderTargetView(&r, None, rtvs.GetCPUDescriptorHandleForHeapStart());
            (r, rtvs)
        }
    }

    pub(super) fn rtv_heap(d: &Unknown) -> (Unknown, u64) {
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
        let create: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let heap = take(unsafe { create(d.as_raw(), &heap_desc, &IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let start: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetCPUDescriptorHandleForHeapStart");
        // SAFETY: an 8-byte struct return.
        let first = unsafe { start(heap.as_raw()) };
        (heap, first)
    }

    pub(super) fn descriptor_heap(d: &Unknown, kind: D3D12_DESCRIPTOR_HEAP_TYPE, count: u32) -> (Unknown, u64) {
        let heap_desc =
            D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: count, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 };
        let create: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let heap = take(unsafe { create(d.as_raw(), &heap_desc, &IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let cpu: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetCPUDescriptorHandleForHeapStart");
        let gpu: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetGPUDescriptorHandleForHeapStart");
        // SAFETY: 8-byte struct returns.
        let (first, gpu_first) = unsafe { (cpu(heap.as_raw()), gpu(heap.as_raw())) };
        assert_eq!(first, gpu_first, "a shader-visible heap is one address for both");
        (heap, first)
    }

    fn words<const N: usize>(at: u64) -> [u32; N] {
        // SAFETY: a descriptor in one of the test's heaps.
        unsafe { std::ptr::read_unaligned(at as *const [u32; N]) }
    }

    /// A title's views go into its shader-visible heap as the console's own descriptors, which a
    /// shader (or the title) reads straight from memory.
    #[test]
    fn views_are_console_descriptors_in_the_heap() {
        use crate::formats::descriptors::{
            BufferDescriptor, ImageType, OOB_RAW, SW_LINEAR, SamplerDescriptor, TextureDescriptor, constant_buffer,
        };
        use crate::xs::views::{CbvDesc, SamplerDesc, SamplerDescX, SrvDesc, UavDesc};
        let Some(d) = title_device() else { return };
        let raw = d.as_raw();
        let (_heap, first) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 8);
        let at = |i: u64| first + 32 * i;
        // SAFETY: the heap's committed memory, made non-zero so null views show.
        unsafe { std::ptr::write_bytes(first as *mut u8, 0xcd, 8 * 32) };

        let up = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(0x1_0000), 0xac3);
        let address = gpu_address(&up);
        let tex = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &D3D12_RESOURCE_DESC { MipLevels: 0, ..target(64) }, 0);
        let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const SrvDesc, u64) = call(raw, "CreateShaderResourceView");
        let uav: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const UavDesc, u64) =
            call(raw, "CreateUnorderedAccessView");
        let cbv: unsafe extern "system" fn(*mut c_void, *const CbvDesc, u64) = call(raw, "CreateConstantBufferView");
        let copy: unsafe extern "system" fn(*mut c_void, u32, u64, u64, u32) = call(raw, "CopyDescriptorsSimple");
        let typed = SrvDesc { format: 41, dimension: 1, mapping: 0x1688, _pad: 0, view: [16, 0, 64, 0, 0, 0] };
        let structured = UavDesc { format: 0, dimension: 1, view: [0, 0, 32, 16, 0, 0, 0, 0] };
        // SAFETY: the view methods' shapes, each into one descriptor of the heap.
        unsafe {
            srv(raw, up.as_raw(), &typed, at(0));
            uav(raw, up.as_raw(), std::ptr::null_mut(), &structured, at(1));
            cbv(raw, &CbvDesc { location: address + 0x100, size: 300, _pad: 0 }, at(2));
            cbv(raw, std::ptr::null(), at(3));
            srv(raw, tex.as_raw(), std::ptr::null(), at(4));
            srv(raw, std::ptr::null_mut(), &typed, at(5));
            srv(raw, up.as_raw(), std::ptr::null(), at(6));
            copy(raw, 1, at(7), at(4), 0);
        }

        let v = BufferDescriptor::plausible(&words(at(0))).expect("a typed buffer V#");
        assert_eq!((v.address, v.stride, v.records, v.format), (address + 64, 4, 64, 22));
        let v = BufferDescriptor::plausible(&words(at(1))).expect("a structured buffer V#");
        assert_eq!((v.address, v.stride, v.records, v.format), (address, 16, 32, 0));
        assert_eq!(words::<4>(at(2)), as_words(constant_buffer(address + 0x100, 300)));
        // SAFETY: the device object's null constant buffer address at +0x10.
        let null_cb = unsafe { *raw.cast::<u8>().add(0x10).cast::<u64>() };
        assert_eq!(words::<4>(at(3)), as_words(constant_buffer(null_cb, 1)));
        assert_eq!(&words::<8>(at(2))[4..], &[0xcdcd_cdcd; 4], "a CBV writes 16 bytes, as the inline one does");
        let t = TextureDescriptor::plausible(&words(at(4))).expect("a texture T#");
        assert_eq!((t.address, t.format, t.width, t.height), (gpu_address(&tex), 56, 64, 64));
        assert_eq!((t.kind, t.sw_mode, t.base_level, t.last_level, t.max_mip), (ImageType::D2, SW_LINEAR, 0, 6, 6));
        assert_eq!(words::<8>(at(5)), [0; 8], "a null resource is the null descriptor");
        let whole = BufferDescriptor::plausible(&words(at(6))).expect("a raw V#");
        assert_eq!((whole.address, whole.size(), whole.oob), (address, 0x1_0000, OOB_RAW));
        assert_eq!(words::<8>(at(7)), words::<8>(at(4)), "copies are byte copies");

        let (_samplers, s0) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, 4);
        let sampler: unsafe extern "system" fn(*mut c_void, *const SamplerDesc, u64) = call(raw, "CreateSampler");
        let sampler_x: unsafe extern "system" fn(*mut c_void, *const SamplerDescX, u64) = call(raw, "CreateSamplerX");
        let linear = SamplerDesc { filter: 0x15, address: [3, 3, 3], max_lod: f32::MAX, ..Default::default() };
        let x = SamplerDescX {
            filter_mag: 1,
            filter_min: 1,
            filter_mip: 2,
            filter_mode: 2,
            address: [1, 1, 1],
            max_lod: 15.0,
            ..Default::default()
        };
        // SAFETY: the sampler methods' shapes, into the sampler heap.
        unsafe {
            sampler(raw, &linear, s0);
            sampler_x(raw, &x, s0 + 16);
            copy(raw, 1, s0 + 32, s0 + 16, 1);
        }
        let s = SamplerDescriptor::plausible(&words(s0)).expect("an S#");
        assert_eq!((s.clamp, s.xy_mag, s.xy_min, s.mip_filter, s.max_lod), ([2; 3], 1, 1, 2, 0xf00));
        let s = SamplerDescriptor::plausible(&words(s0 + 16)).expect("an S# from the console's description");
        assert_eq!((s.clamp, s.filter_mode, s.mip_filter), ([0; 3], 2, 2));
        assert_eq!(words::<4>(s0 + 32), words::<4>(s0 + 16));
    }

    fn as_words(q: [u64; 2]) -> [u32; 4] {
        [q[0] as u32, (q[0] >> 32) as u32, q[1] as u32, (q[1] >> 32) as u32]
    }

    type WaitFrame = unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void, u32, *mut u64) -> Hresult;

    #[repr(C)]
    struct PlaneParams {
        token: u64,
        count: u32,
        resources: *const *mut c_void,
        source: *const c_void,
        dest: *const [f32; 4],
        color_space: u32,
        filter: u32,
        extended_count: u32,
        extended: *const c_void,
        flags: u32,
    }

    /// The whole path a title's frame takes: frame events pace it, it clears its own display
    /// resource, presents it, the presenter draws it (here into a target it reads back), reports
    /// the flip, and the title's statistics and flip event see it.
    #[test]
    fn a_paced_frame_reaches_the_screen_and_its_flip_comes_back() {
        let Some(d) = title_device() else { return };
        let set: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32) -> Hresult = call(d.as_raw(), "SetFrameIntervalX");
        // SAFETY: SetFrameIntervalX's shape: 30 Hz, one interval to the screen.
        assert_eq!(unsafe { set(d.as_raw(), std::ptr::null_mut(), 33_333, 1, 0) }, crate::xs::com::S_FALSE);
        let wait: WaitFrame = call(d.as_raw(), "WaitFrameEventX");

        let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(64), 0x4);
        let (_heap, rtv) = rtv_heap(&d);
        let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: CreateRenderTargetView's shape.
        unsafe { view(d.as_raw(), rt.as_raw(), std::ptr::null(), rtv) };
        let (q, a, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let l = list(&d, DIRECT, &a);
        let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
            call(l.as_raw(), "ClearRenderTargetView");
        // SAFETY: ClearRenderTargetView's shape.
        unsafe { clear(l.as_raw(), rtv, &[0.0, 1.0, 0.0, 1.0], 0, std::ptr::null()) };
        transition(&l, &rt, 0x4, STATE_PRESENT);
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);

        // The token is taken last, just before PresentX: the pacer keeps statistics for its last
        // HISTORY frames only (about half a second at 30 Hz), and the setup above can take longer
        // than that on a loaded machine, which would age the frame out before the test asks.
        let mut tokens = Vec::new();
        let mut times = Vec::new();
        for _ in 0..5 {
            let mut token = 0u64;
            // SAFETY: WaitFrameEventX's shape: the origin, one second at most.
            assert_eq!(unsafe { wait(d.as_raw(), 0, 1000, std::ptr::null(), 0, &mut token) }, S_OK);
            tokens.push(token);
            times.push(std::time::Instant::now());
        }
        assert!(tokens.windows(2).all(|w| w[1] > w[0]), "a new token each origin: {tokens:?}");
        let mean = times[4].duration_since(times[1]).as_secs_f64() / 3.0 * 1000.0;
        assert!((25.0..45.0).contains(&mean), "origins {mean:.1} ms apart at 30 Hz");
        let token = *tokens.last().unwrap();
        let resources = [rt.as_raw()];
        let plane = PlaneParams {
            token,
            count: 1,
            resources: resources.as_ptr(),
            source: std::ptr::null(),
            dest: std::ptr::null(),
            color_space: 0,
            filter: 0,
            extended_count: 0,
            extended: std::ptr::null(),
            flags: 0,
        };
        let present: unsafe extern "system" fn(*mut c_void, u32, *const PlaneParams, *const c_void) -> Hresult =
            call(q.as_raw(), "PresentX");
        // SAFETY: PresentX's shape.
        assert_eq!(unsafe { present(q.as_raw(), 1, &plane, std::ptr::null()) }, S_OK);
        signal(&q, &f, 1);

        let frame = crate::xs::screen::next(Duration::from_secs(2)).expect("the presented frame");
        assert_eq!((frame.token, frame.planes.len()), (token, 1));
        let device = crate::xs::entry::device().unwrap().inner.gpu.device.clone();
        let (w, h) = (32u32, 18u32);
        let (out, rtvs) = host_target(&device, w, h);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256 * u64::from(h)), 0x400);
        let back_host = crate::xs::testing::host_resource(&back);
        // SAFETY: the presenter's own queue, list and fence, used on this thread only.
        unsafe {
            let present_queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let host_list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            let mut blit = crate::blit::Blit::new(&device, DXGI_FORMAT_R8G8B8A8_UNORM).unwrap();
            blit.record(&host_list, &frame, rtvs.GetCPUDescriptorHandleForHeapStart(), w, h);
            host_list.ResourceBarrier(&[crate::d3d::transition(
                &out,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&out),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back_host),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            host_list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            host_list.Close().unwrap();
            frame.wait_on(&present_queue).unwrap();
            present_queue.ExecuteCommandLists(&[Some(host_list.cast().unwrap())]);
            let done: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            present_queue.Signal(&done, 1).unwrap();
            done.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        }
        // SAFETY: a mapped readback buffer the GPU is done with.
        let pixels = unsafe { std::slice::from_raw_parts(map(&back), 256 * h as usize) };
        for y in [0usize, 9, 17] {
            for x in [0usize, 16, 31] {
                assert_eq!(&pixels[y * 256 + x * 4..][..4], [0, 255, 0, 255], "pixel {x},{y}");
            }
        }
        wait_cpu(&f, 1);

        crate::xs::screen::flipped(token);
        let stats: unsafe extern "system" fn(*mut c_void, u64, u32, *mut u32, *mut [u64; 7]) -> Hresult =
            call(d.as_raw(), "GetFrameStatisticsX");
        let mut entries = [[0u64; 7]; 4];
        let mut n = 4u32;
        // SAFETY: GetFrameStatisticsX's shape.
        assert_eq!(unsafe { stats(d.as_raw(), token, 0x1000 | 0x10000, &mut n, entries.as_mut_ptr()) }, S_OK);
        assert_eq!(n, 2, "present and display");
        assert!(entries[0][2] != 0 && entries[1][3] >= entries[0][2], "the flip follows the present");
        let mut none = 0u64;
        // SAFETY: WaitFrameEventX's shape: the flip, no waiting.
        assert_eq!(unsafe { wait(d.as_raw(), 2, 0, std::ptr::null(), 0, &mut none) }, S_OK, "the flip event fired");
    }

    /// The composite reads each plane from its colour space into the target's sRGB and BT.709, in
    /// the plain form of its format: an HDR10 plane's 100 nits come out as sRGB's 0.5 linear, an
    /// sRGB-format plane's bytes come out as they are, not linearized, and a translucent scRGB
    /// plane is converted from its straight colour and premultiplied again.
    #[test]
    fn a_plane_is_drawn_from_its_colour_space_into_the_targets() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
        let Some(d) = title_device() else { return };
        let device = crate::xs::entry::device().unwrap().inner.gpu.device.clone();
        let pq_100_nits = 0.5081;
        for (format, clear, alpha, color_space, expected) in [
            (DXGI_FORMAT_R10G10B10A2_UNORM, pq_100_nits, 1.0, 12, [188u8, 255]),
            (DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, 0.5, 1.0, 0, [188, 255]),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 0.25, 0.5, 1, [94, 128]),
        ] {
            let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &D3D12_RESOURCE_DESC { Format: format, ..target(16) }, 0x4);
            let (_heap, rtv) = rtv_heap(&d);
            let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
            // SAFETY: CreateRenderTargetView's shape.
            unsafe { view(d.as_raw(), rt.as_raw(), std::ptr::null(), rtv) };
            let (q, a, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
            let l = list(&d, DIRECT, &a);
            let clear_view: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                call(l.as_raw(), "ClearRenderTargetView");
            // SAFETY: ClearRenderTargetView's shape.
            unsafe { clear_view(l.as_raw(), rtv, &[clear, clear, clear, alpha], 0, std::ptr::null()) };
            transition(&l, &rt, 0x4, STATE_PRESENT);
            assert_eq!(close(&l), S_OK);
            execute(&q, &[&l]);
            signal(&q, &f, 1);
            wait_cpu(&f, 1);
            let resources = [rt.as_raw()];
            let plane = PlaneParams {
                token: 1,
                count: 1,
                resources: resources.as_ptr(),
                source: std::ptr::null(),
                dest: std::ptr::null(),
                color_space,
                filter: 0,
                extended_count: 0,
                extended: std::ptr::null(),
                flags: 0,
            };
            // SAFETY: one plane parameter block in the console's layout.
            let (_, planes) = unsafe { crate::xs::frame::planes(1, (&raw const plane).cast()) }.unwrap();
            // SAFETY: a fence already at the frame's value.
            let fence: ID3D12Fence = unsafe { device.CreateFence(1, D3D12_FENCE_FLAG_NONE) }.unwrap();
            let frame = crate::xs::ScreenFrame { token: 1, planes, fence, value: 1 };
            let pixels = composite(&device, &frame, 8, 8);
            let px = &pixels[4 * 256 + 4 * 4..][..4];
            assert!(
                px[..3].iter().all(|&c| c.abs_diff(expected[0]) <= 2) && px[3].abs_diff(expected[1]) <= 1,
                "format {format:?}, colour space {color_space}: {px:?}"
            );
        }
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// `frame` drawn by the composite into a `w` x `h` target, read back with rows 256 bytes apart.
    fn composite(device: &ID3D12Device, frame: &crate::xs::ScreenFrame, w: u32, h: u32) -> Vec<u8> {
        let (out, rtvs) = host_target(device, w, h);
        let mut back: Option<ID3D12Resource> = None;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256 * u64::from(h),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        // SAFETY: our own queue, list, buffer and fence, used on this thread only, the buffer read once the GPU is done.
        unsafe {
            device
                .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
                .unwrap();
            let back = back.unwrap();
            let present_queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let host_list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            let mut blit = crate::blit::Blit::new(device, DXGI_FORMAT_R8G8B8A8_UNORM).unwrap();
            blit.record(&host_list, frame, rtvs.GetCPUDescriptorHandleForHeapStart(), w, h);
            host_list.ResourceBarrier(&[crate::d3d::transition(
                &out,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&out),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            host_list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            host_list.Close().unwrap();
            frame.wait_on(&present_queue).unwrap();
            present_queue.ExecuteCommandLists(&[Some(host_list.cast().unwrap())]);
            let done: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            present_queue.Signal(&done, 1).unwrap();
            done.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut at = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at)).unwrap();
            let pixels = std::slice::from_raw_parts(at.cast::<u8>(), 256 * h as usize).to_vec();
            back.Unmap(0, None);
            pixels
        }
    }

    /// Each queue's GPU time reaches the telemetry books, without the queue waiting for it.
    #[test]
    fn queue_time_reaches_telemetry() {
        let Some(d) = title_device() else { return };
        let (q, f) = (queue(&d, DIRECT), fence(&d));
        let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(1024), 0x4);
        let (_heap, rtv) = rtv_heap(&d);
        let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: CreateRenderTargetView's shape.
        unsafe { view(d.as_raw(), rt.as_raw(), std::ptr::null(), rtv) };
        {
            let i = 1;
            let a = allocator(&d, DIRECT);
            let l = list(&d, DIRECT, &a);
            let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                call(l.as_raw(), "ClearRenderTargetView");
            for _ in 0..16 {
                // SAFETY: ClearRenderTargetView's shape.
                unsafe { clear(l.as_raw(), rtv, &[0.5, 0.5, 0.5, 1.0], 0, std::ptr::null()) };
            }
            assert_eq!(close(&l), S_OK);
            execute(&q, &[&l]);
            signal(&q, &f, i);
            wait_cpu(&f, i);
        }
        // SAFETY: a live queue of ours.
        let name = unsafe { crate::xs::com::downcast::<crate::xs::queue::Queue>(q.as_raw()) }.unwrap().inner.name.clone();
        std::thread::sleep(Duration::from_millis(300));
        let loads = xsemu_telemetry::gpu::queue_loads(std::time::Instant::now(), Duration::from_secs(5));
        let mine = loads.iter().find(|l| l.name == name).expect("the queue has a row");
        assert!(mine.load > 0.0, "one submit, then idle, is still booked: {loads:?}");
    }
}

/// The host resource behind a console resource.
fn bindless_of(d: &Unknown) -> std::sync::Arc<super::heaps::Bindless> {
    // SAFETY: the title's device is ours.
    unsafe { super::com::downcast::<super::device::Device>(d.as_raw()) }.unwrap().inner.bindless.clone()
}

fn host_resource(r: &Unknown) -> windows::Win32::Graphics::Direct3D12::ID3D12Resource {
    // SAFETY: a live resource of ours.
    unsafe { super::com::downcast::<super::resource::Resource>(r.as_raw()) }.unwrap().inner.host().clone()
}

mod bindless {
    use super::*;
    use crate::xs::bindless::{NONE, UNRESOLVED};
    use crate::xs::com::downcast;
    use crate::xs::device::Device;
    use windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_DESC;

    fn bindless(d: &Unknown) -> std::sync::Arc<crate::xs::heaps::Bindless> {
        // SAFETY: the title's device is ours.
        unsafe { downcast::<Device>(d.as_raw()) }.unwrap().inner.bindless.clone()
    }

    /// A console descriptor heap of `kind` through `CreateDescriptorHeap`, and its first CPU handle.
    fn heap(d: &Unknown, kind: i32, count: u32, flags: i32) -> (Unknown, u64) {
        let f: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_TYPE(kind),
            NumDescriptors: count,
            Flags: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_HEAP_FLAGS(flags),
            NodeMask: 0,
        };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let h = take(unsafe { f(d.as_raw(), &desc, &crate::xs::abi::IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let start: unsafe extern "system" fn(*mut c_void) -> u64 = call(h.as_raw(), "GetCPUDescriptorHandleForHeapStart");
        // SAFETY: the method's shape.
        let s = unsafe { start(h.as_raw()) };
        (h, s)
    }

    #[test]
    fn a_shader_visible_heaps_descriptors_resolve_to_host_indices_until_it_goes() {
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        let b = bindless(&d);
        let (h, start) = heap(&d, 0, 64, 1);
        let first = b.resolve(start);
        assert_ne!(first, UNRESOLVED);
        assert_eq!(b.resolve(start + 5 * 32), first + 5);
        assert_eq!(b.resolve(start + 64 * 32), UNRESOLVED, "past its end");
        assert_eq!(b.resolve(start + 8), UNRESOLVED, "inside a descriptor");
        let (s, sampler_start) = heap(&d, 1, 16, 1);
        assert_ne!(b.resolve_sampler(sampler_start + 2 * 16), UNRESOLVED);
        let (_cpu_only, cpu_start) = heap(&d, 0, 8, 0);
        assert_eq!(b.resolve(cpu_start), UNRESOLVED, "only shader-visible heaps are mirrored");
        drop((h, s));
        assert_eq!(b.resolve(start), UNRESOLVED);
        assert_eq!(b.resolve_sampler(sampler_start), UNRESOLVED);
        let (_again, again) = heap(&d, 0, 64, 1);
        assert_eq!(b.resolve(again), first, "its range is reused");
    }

    #[test]
    fn buffers_with_memory_of_their_own_are_in_the_directory_while_they_live() {
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let gpu_only =
            resources::committed(&d, windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_DEFAULT, &resources::buffer_uav(0x3_0000), 0);
        let at = resources::gpu_address(&gpu_only);
        for page in [at, at + 0x1_0000 + 0x40, at + 0x2_ffff] {
            let e = b.lookup(page);
            assert_ne!(e.srv, NONE);
            assert_eq!(e.uav, e.srv + 1, "a GPU-only buffer that allows UAVs is writable by address");
            assert_eq!(e.offset as u64, (page - at) & !0xffff);
            assert_eq!(b.gpu_entry(page), e, "the GPU's copy matches");
        }
        // Tests running beside this one make buffers too, and the host may place one right after
        // this buffer or, once it's gone, where it was: the pages past its end and its own pages
        // once dropped hold no entry of this buffer's, whatever else they hold.
        let ours = b.lookup(at).srv;
        assert_ne!(b.lookup(at + 0x3_0000).srv, ours, "past its end");
        drop(gpu_only);
        assert_ne!(b.lookup(at).srv, ours);
        assert_ne!(b.gpu_entry(at).srv, ours);

        let up =
            resources::committed(&d, windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_UPLOAD, &resources::buffer(0x1_0000), 0xac3);
        let at = resources::gpu_address(&up);
        if at.is_multiple_of(0x1_0000) {
            let e = b.lookup(at);
            assert_ne!(e.srv, NONE);
            assert_eq!(e.uav, NONE, "upload memory is read-only to shaders");
        } else {
            println!("SKIPPED: this host maps upload buffers off a 64 KiB page");
        }
    }

    /// A small bindless heap of its own on the host device, so no other test takes its directory's
    /// blocks, and a host buffer to view.
    fn own_bindless() -> Option<(Unknown, crate::xs::heaps::Bindless, windows::Win32::Graphics::Direct3D12::ID3D12Resource)> {
        let d = title_device()?;
        let b = crate::xs::heaps::Bindless::new(&crate::xs::entry::tests::host_device()?, 4096).unwrap();
        let up =
            resources::committed(&d, windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_UPLOAD, &resources::buffer(0x2_0000), 0xac3);
        Some((d, b, host_resource(&up)))
    }

    /// The device asks the host which formats load through typed UAVs; every D3D12 device loads the
    /// three 32-bit single-channel formats, and none loads what it can't view.
    #[test]
    fn the_device_knows_which_formats_load_through_typed_uavs() {
        let Some((_d, b, _)) = own_bindless() else { return };
        for r32 in [41, 42, 43] {
            assert!(b.uav_formats.typed_load(r32), "format {r32}");
        }
        assert!(!b.uav_formats.typed_uav(71), "BC1 has no typed UAVs");
        for format in 0..xsemu_shader::binding::UavFormats::FORMATS {
            assert!(!b.uav_formats.typed_load(format) || b.uav_formats.typed_uav(format));
        }
    }

    #[test]
    fn a_recycled_directory_block_carries_no_stale_entries_to_the_gpu() {
        let Some((_d, b, host)) = own_bindless() else { return };
        let (one, other) = (0x7100_0003_0000u64, 0x7200_0007_0000u64);
        let first = b.map_buffer(&host, one, 0x1_0000, false).unwrap();
        assert_ne!(b.gpu_entry(one).srv, NONE);
        b.unmap(first);
        let second = b.map_buffer(&host, other, 0x1_0000, false).unwrap();
        assert_ne!(b.gpu_entry(other).srv, NONE);
        assert_eq!(
            b.gpu_entry(other - 0x4_0000),
            crate::xs::bindless::Entry::UNMAPPED,
            "page 3 of the reused block was cleared on the GPU"
        );
        b.unmap(second);
    }

    #[test]
    fn a_full_directory_refuses_and_leaves_nothing_mapped() {
        let Some((_d, b, host)) = own_bindless() else { return };
        let region = |i: u64| (0x7300 + i) << 32;
        let held: Vec<_> = (0..crate::xs::heaps::BLOCKS as u64).map(|i| b.map_buffer(&host, region(i), 0x1_0000, false).unwrap()).collect();
        let last = region(crate::xs::heaps::BLOCKS as u64);
        assert!(b.map_buffer(&host, last, 0x1_0000, false).is_none());
        assert_eq!(b.lookup(last), crate::xs::bindless::Entry::UNMAPPED);
        assert_eq!(b.gpu_entry(last), crate::xs::bindless::Entry::UNMAPPED);
        let straddle = last - 0x1_0000;
        assert!(b.map_buffer(&host, straddle, 0x2_0000, false).is_none(), "its second page needs a block there isn't");
        assert_eq!(b.lookup(straddle).srv, NONE, "its first page was rolled back");
        for h in held {
            b.unmap(h);
        }
        assert!(b.map_buffer(&host, last, 0x1_0000, false).is_some(), "blocks come back");
    }

    /// Buffer descriptors the title makes in a shader-visible heap take no host views: shaders read a V#'s memory by
    /// address, through the directory. A constant buffer, a typed buffer and a buffer's UAV each leave their resource
    /// remap entry naming the null pair and take no pair from the pool; a texture beside them takes one.
    #[test]
    fn buffer_descriptors_take_no_host_views() {
        use crate::xs::heaps::NULL_PAIR;
        use windows::Win32::Graphics::Direct3D12::*;

        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let src = resources::committed(&d, D3D12_HEAP_TYPE_UPLOAD, &resources::buffer(0x1_0000), 0xac3);
        let out = resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &resources::buffer_uav(0x1_0000), 0x8);
        let tex = resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &resources::target(64), 0);
        let (_h, start) = heap(&d, 0, 4, 1);
        let at = resources::gpu_address(&src);
        let cbv: unsafe extern "system" fn(*mut c_void, *const crate::xs::views::CbvDesc, u64) =
            call(d.as_raw(), "CreateConstantBufferView");
        let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const crate::xs::views::SrvDesc, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        let uav: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const c_void, u64) =
            call(d.as_raw(), "CreateUnorderedAccessView");
        let typed = crate::xs::views::SrvDesc { format: 42, dimension: 1, mapping: 0x1688, _pad: 0, view: [8, 0, 4, 0, 0, 0] };
        // SAFETY: the methods' shapes, on slots of the heap.
        unsafe {
            cbv(d.as_raw(), &crate::xs::views::CbvDesc { location: at + 0x100, size: 256, _pad: 0 }, start);
            srv(d.as_raw(), src.as_raw(), &typed, start + 32);
            uav(d.as_raw(), out.as_raw(), std::ptr::null_mut(), std::ptr::null(), start + 64);
            srv(d.as_raw(), tex.as_raw(), std::ptr::null(), start + 96);
        }
        submit(&d);
        let host = |at: u64| b.host_index(b.resolve(at));
        assert_eq!([host(start), host(start + 32), host(start + 64)], [NULL_PAIR; 3], "buffers name the null pair");
        assert_ne!(host(start + 96), NULL_PAIR, "the texture has its views");
        // Each slot's own pair, not the pool's count: other tests take and free pairs at the same time.
        let holds = |at: u64| b.holds_pair(b.resolve(at));
        assert_eq!([holds(start), holds(start + 32), holds(start + 64)], [false; 3], "buffers take no pair");
        assert!(holds(start + 96), "the texture takes one");
    }

    #[test]
    fn console_samplers_share_one_host_sampler_per_distinct_s() {
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let (_h, start) = heap(&d, 1, 4, 1);
        let make: unsafe extern "system" fn(*mut c_void, *const crate::xs::views::SamplerDesc, u64) = call(d.as_raw(), "CreateSampler");
        let point = crate::xs::views::SamplerDesc {
            filter: 0,
            address: [1, 1, 1],
            max_anisotropy: 1,
            comparison: 1,
            max_lod: 15.0,
            ..Default::default()
        };
        let linear = crate::xs::views::SamplerDesc { filter: 0x15, ..point };
        // SAFETY: CreateSampler's shape, on slots of the heap.
        unsafe {
            make(d.as_raw(), &point, start);
            make(d.as_raw(), &linear, start + 16);
            make(d.as_raw(), &point, start + 32);
        }
        submit(&d);
        let entry = |slot: u64| b.remap_entry(b.resolve_sampler(start + slot * 16));
        assert_eq!(entry(0), entry(2), "one host sampler for the same S#");
        assert_ne!(entry(0), entry(1));
        assert!(entry(0) < crate::xs::heaps::SAMPLERS && entry(1) < crate::xs::heaps::SAMPLERS);
    }

    /// A heap is synced only once it is made: a submit on another thread while it is being made doesn't mirror its
    /// slots from the pages that opening it for the GPU marked written, before the title wrote any.
    #[test]
    fn a_heap_made_while_another_thread_submits_has_no_slot_mirrored_before_the_title_writes_one() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let done = Arc::new(AtomicBool::new(false));
        let (worker, stop) = (d.clone(), done.clone());
        let submits = xsemu_telemetry::thread::spawn("test.submit", xsemu_telemetry::thread::Role::Title, move || {
            while !stop.load(Ordering::Relaxed) {
                submit(&worker);
            }
        })
        .unwrap();
        let entries: Vec<u32> = (0..16)
            .map(|_| {
                let (_h, start) = heap(&d, 1, 4096, 1);
                b.remap_entry(b.resolve_sampler(start + 4000 * 16))
            })
            .collect();
        done.store(true, Ordering::Relaxed);
        submits.join().unwrap();
        assert_eq!(entries, [NONE; 16], "no slot mirrored");
    }

    /// A title writes descriptors with its own stores; the mirror follows at its next submit, slot
    /// by slot, and leaves the slots it didn't change alone.
    #[test]
    fn descriptors_the_title_writes_itself_are_mirrored_at_its_next_submit() {
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let (_h, start) = heap(&d, 1, 4096, 1);
        let make: unsafe extern "system" fn(*mut c_void, *const crate::xs::views::SamplerDesc, u64) = call(d.as_raw(), "CreateSampler");
        let point = crate::xs::views::SamplerDesc {
            filter: 0,
            address: [1, 1, 1],
            max_anisotropy: 1,
            comparison: 1,
            max_lod: 15.0,
            ..Default::default()
        };
        let linear = crate::xs::views::SamplerDesc { filter: 0x15, ..point };
        let far = start + 4000 * 16;
        // SAFETY: CreateSampler's shape, on slots of the heap.
        unsafe {
            make(d.as_raw(), &point, start);
            make(d.as_raw(), &linear, start + 16);
        }
        submit(&d);
        let entry = |at: u64| b.remap_entry(b.resolve_sampler(at));
        let (point_i, linear_i) = (entry(start), entry(start + 16));
        assert_eq!(entry(far), NONE, "a slot never written");

        // SAFETY: slots of the heap, written as a title writes them: plain stores of an S#.
        unsafe {
            std::ptr::copy_nonoverlapping((start + 16) as *const u8, far as *mut u8, 16);
            std::ptr::copy_nonoverlapping((start + 16) as *const u8, start as *mut u8, 16);
        }
        assert_eq!(entry(far), NONE, "nothing is mirrored before the submit");
        submit(&d);
        assert_eq!(entry(far), linear_i, "a slot on a page of its own");
        assert_eq!(entry(start), linear_i, "a slot rewritten");
        assert_eq!(entry(start + 16), linear_i);
        assert_ne!(point_i, linear_i);
    }

    /// A slot the title first writes with zeros, which is what the mirror's copy starts as, is
    /// still mirrored: a zero S# is a sampler.
    /// A shader-visible heap is below 4 GiB, where the console's 32-bit table addresses reach it.
    #[test]
    fn shader_visible_heaps_sit_below_4_gib() {
        let Some(d) = title_device() else { return };
        for kind in [0, 1, 4] {
            let (_h, start) = heap(&d, kind, 4096, 1);
            assert!(start + 4096 * 32 <= 1 << 32, "type {kind} at {start:#x}");
        }
    }

    #[test]
    fn a_fresh_slot_written_with_zeros_is_mirrored() {
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let (_h, start) = heap(&d, 1, 8, 1);
        // SAFETY: a slot of the heap, written as a title writes it.
        unsafe { std::ptr::write_bytes((start + 5 * 16) as *mut u8, 0, 16) };
        submit(&d);
        assert_ne!(b.remap_entry(b.resolve_sampler(start + 5 * 16)), NONE);
    }

    /// Program code copied for translated programs to read is in the directory, read-only, at a 256-byte aligned address,
    /// and its span is used again once the copy is dropped.
    #[test]
    fn program_code_is_in_the_directory_while_its_copy_lives() {
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        // SAFETY: the title's device is ours.
        let device = unsafe { downcast::<Device>(d.as_raw()) }.unwrap();
        let b = &device.inner.bindless;
        let code: Vec<u32> = (0..100).collect();
        let first = device.inner.code.place(&device.inner.gpu.device, b, &code).unwrap();
        let second = device.inner.code.place(&device.inner.gpu.device, b, &code).unwrap();
        assert!(first.address().is_multiple_of(256) && second.address().is_multiple_of(256));
        assert!(second.address() >= first.address() + 400, "copies don't overlap");
        let entry = b.lookup(first.address());
        assert_ne!(entry.srv, NONE);
        assert_eq!(entry.uav, NONE, "code is read-only to shaders");
        let at = first.address();
        drop(first);
        assert_eq!(device.inner.code.place(&device.inner.gpu.device, b, &code[..10]).unwrap().address(), at, "its span is free again");
    }

    /// A console heap bigger than the host heap is made, and only the slots that hold a texture view take
    /// a host pair, named by their resource remap entry; a slot that goes null gives its pair back.
    #[test]
    fn a_console_heap_larger_than_the_host_heap_takes_pairs_only_for_its_views() {
        use crate::xs::heaps::{HEAP_DESCRIPTORS, NULL_PAIR};
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        let b = bindless(&d);
        let slots = 1_245_184u32;
        assert!(slots > HEAP_DESCRIPTORS);
        let (_h, start) = heap(&d, 0, slots, 1);
        let last = start + u64::from(slots - 1) * 32;
        assert_ne!(b.resolve(last), UNRESOLVED);
        let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const crate::xs::views::SrvDesc, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        let tex = super::resources::committed(
            &d,
            windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_DEFAULT,
            &super::resources::target(64),
            0,
        );
        let before = b.pairs_in_use();
        // SAFETY: the method's shape, on the first and last slots of the heap.
        unsafe {
            srv(d.as_raw(), tex.as_raw(), std::ptr::null(), start);
            srv(d.as_raw(), tex.as_raw(), std::ptr::null(), last);
        }
        submit(&d);
        assert_eq!(b.pairs_in_use(), before + 2, "two views, two pairs");
        let pair = b.host_index(b.resolve(last));
        assert!(pair != NULL_PAIR && pair < b.uav_offset, "{pair}");
        assert_eq!(b.host_index(b.resolve(start + 32)), NULL_PAIR, "a slot never written names the null pair");

        // SAFETY: the last slot, zeroed as a title clears it.
        unsafe { std::ptr::write_bytes(last as *mut u8, 0, 32) };
        submit(&d);
        assert_eq!(b.host_index(b.resolve(last)), NULL_PAIR);
        assert_eq!(b.pairs_in_use(), before + 1, "the cleared slot gave its pair back");
    }

    /// A view moved to an earlier slot while the pool is full gets the pair its old slot gives back
    /// in the same sync, rather than staying null.
    #[test]
    fn a_slot_the_pool_was_full_for_takes_the_next_pair_given_back() {
        use crate::xs::com::E_OUTOFMEMORY;
        use crate::xs::failures::count_here as count;
        use crate::xs::heaps::NULL_PAIR;
        const FULL: &str = "ID3D12Device::CreateShaderResourceView/CreateUnorderedAccessView (the host descriptor pool is full)";
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        let b = bindless(&d);
        let (_h, start) = heap(&d, 0, 4, 1);
        let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const crate::xs::views::SrvDesc, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        let tex = super::resources::committed(
            &d,
            windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_DEFAULT,
            &super::resources::target(64),
            0,
        );
        let held = b.hold_pool(1);
        // SAFETY: the method's shape, on slot 2 of the heap.
        unsafe { srv(d.as_raw(), tex.as_raw(), std::ptr::null(), start + 64) };
        submit(&d);
        assert_ne!(b.host_index(b.resolve(start + 64)), NULL_PAIR, "the last pair");
        let failed = count(FULL, E_OUTOFMEMORY);

        // SAFETY: slots 0 and 2: the view copied to the first, the last cleared, as a title moves it.
        unsafe {
            std::ptr::copy_nonoverlapping((start + 64) as *const u8, start as *mut u8, 32);
            std::ptr::write_bytes((start + 64) as *mut u8, 0, 32);
        }
        submit(&d);
        assert!(count(FULL, E_OUTOFMEMORY) > failed, "slot 0 found the pool full first");
        assert_eq!(b.host_index(b.resolve(start + 64)), NULL_PAIR);
        assert_ne!(b.host_index(b.resolve(start)), NULL_PAIR, "and took slot 2's pair in the same sync");
        b.give_back(held);
    }

    /// A slot rewritten from one V# to another is left alone by the sync, and still takes views when a T# comes back.
    #[test]
    fn a_slot_between_buffers_keeps_no_views_and_takes_them_for_a_texture_again() {
        use crate::formats::descriptors::constant_buffer;
        use crate::xs::heaps::NULL_PAIR;
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        let b = bindless(&d);
        let (_h, start) = heap(&d, 0, 4, 1);
        let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const crate::xs::views::SrvDesc, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        let tex = super::resources::committed(
            &d,
            windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_DEFAULT,
            &super::resources::target(64),
            0,
        );
        let slot = start + 32;
        // SAFETY: the method's shape, on slot 1 of the heap.
        unsafe { srv(d.as_raw(), tex.as_raw(), std::ptr::null(), slot) };
        submit(&d);
        assert_ne!(b.host_index(b.resolve(slot)), NULL_PAIR, "a texture's views");
        let mut texture = [0u8; 32];
        // SAFETY: slot 1's bytes.
        unsafe { std::ptr::copy_nonoverlapping(slot as *const u8, texture.as_mut_ptr(), 32) };
        let put = |words: [u64; 2]| {
            let mut bytes = [0u8; 32];
            bytes[..8].copy_from_slice(&words[0].to_le_bytes());
            bytes[8..16].copy_from_slice(&words[1].to_le_bytes());
            // SAFETY: slot 1, written as a title writes it.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), slot as *mut u8, 32) };
        };
        put(constant_buffer(0x2_0000_0000, 256));
        submit(&d);
        assert_eq!(b.host_index(b.resolve(slot)), NULL_PAIR, "a buffer gives the texture's views back");
        put(constant_buffer(0x2_0000_1000, 512));
        submit(&d);
        assert_eq!(b.host_index(b.resolve(slot)), NULL_PAIR, "another buffer takes none");
        // SAFETY: slot 1 again, the texture's bytes back.
        unsafe { std::ptr::copy_nonoverlapping(texture.as_ptr(), slot as *mut u8, 32) };
        submit(&d);
        assert_ne!(b.host_index(b.resolve(slot)), NULL_PAIR, "the texture takes views again");
    }

    /// A slot the pool turned away takes the descriptors given back by raw views let go of, at the next sync, though
    /// neither its bytes nor its resource changed.
    #[test]
    fn a_slot_the_pool_turned_away_takes_what_raw_views_give_back() {
        use crate::xs::heaps::NULL_PAIR;
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        let b = bindless(&d);
        let (_h, start) = heap(&d, 0, 4, 1);
        let gpu = super::resources::committed(
            &d,
            windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_DEFAULT,
            &super::resources::buffer_uav(0x1_0000),
            0,
        );
        // SAFETY: a resource of the title's device.
        let host = unsafe { crate::xs::com::downcast::<crate::xs::resource::Resource>(gpu.as_raw()) }.unwrap().inner.host().clone();
        let views = b.views_over(&host, 0x1_0000).expect("raw views");
        let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const crate::xs::views::SrvDesc, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        let tex = super::resources::committed(
            &d,
            windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_DEFAULT,
            &super::resources::target(64),
            0,
        );
        let held = b.hold_pool(0);
        // SAFETY: the method's shape, on slot 1 of the heap.
        unsafe { srv(d.as_raw(), tex.as_raw(), std::ptr::null(), start + 32) };
        submit(&d);
        assert_eq!(b.host_index(b.resolve(start + 32)), NULL_PAIR, "the pool is full");
        submit(&d);
        assert_eq!(b.host_index(b.resolve(start + 32)), NULL_PAIR, "and nothing was given back");
        b.free_views(views);
        submit(&d);
        assert_ne!(b.host_index(b.resolve(start + 32)), NULL_PAIR, "the raw views were");
        b.give_back(held);
    }

    /// A resource table a title wrote in its own memory and bound is in the GPU address directory, so programs can read
    /// its descriptors from memory, until the allocator of the lists that bound it is reset; a sampler table isn't.
    #[test]
    fn a_loose_resource_table_is_in_the_directory_until_its_allocator_is_reset() {
        use crate::xs::bindless::Entry;
        use crate::xs::failures::count_here as count;
        use crate::xs::rootsig::TableSpan;
        const SITE: &str = "a loose descriptor table's pages in the GPU address directory";
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let memory = || {
            let mut region = xsemu_memory::Region::reserve(None, 0x10000, xsemu_telemetry::Owner::TitleGraphics).unwrap();
            region.commit(0, 0x10000, xsemu_memory::Protect::ReadWrite).unwrap();
            region
        };
        let (tables, sampler_tables) = (memory(), memory());
        let (table, samplers) = (tables.base() + 0x100, sampler_tables.base() + 0x100);
        assert_eq!(b.lookup(table), Entry::UNMAPPED, "nothing holds the table's page yet");
        let a = allocator(&d, 0);
        // SAFETY: the title's allocator is ours.
        let alloc = unsafe { downcast::<crate::xs::allocator::Allocator>(a.as_raw()) }.unwrap();
        let refused = count(SITE, 0x8000_4001_u32 as i32);
        assert!(alloc.inner.loose_table(table, TableSpan { descriptors: Some(4), sampler: false }).is_some());
        if count(SITE, 0x8000_4001_u32 as i32) > refused {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        }
        assert_ne!(b.lookup(table), Entry::UNMAPPED, "the bound table's page");
        assert!(alloc.inner.loose_table(samplers, TableSpan { descriptors: Some(4), sampler: true }).is_some());
        assert_eq!(b.lookup(samplers), Entry::UNMAPPED, "a sampler table's page");
        assert_eq!(simple(&a, "Reset"), S_OK);
        assert_eq!(b.lookup(table), Entry::UNMAPPED, "let go at the reset");
    }

    /// A mirrored slot remembers the title address its descriptor names, so the resource made or
    /// released there sends it back to the mirror.
    #[test]
    fn a_mirrored_slot_depends_on_the_address_its_descriptor_names() {
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let (_h, start) = heap(&d, 0, 8, 1);
        let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const crate::xs::views::SrvDesc, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        let tex = super::resources::committed(
            &d,
            windows::Win32::Graphics::Direct3D12::D3D12_HEAP_TYPE_DEFAULT,
            &super::resources::target(64),
            0,
        );
        // SAFETY: the method's shape, on a slot of the heap.
        unsafe { srv(d.as_raw(), tex.as_raw(), std::ptr::null(), start + 32) };
        submit(&d);
        assert_eq!(b.target_of(start + 32), Some(super::resources::gpu_address(&tex)));
        assert_eq!(b.target_of(start), None, "a slot never written");
    }

    /// Work a list still open sends with `KickoffX` sees the descriptors written before it.
    #[test]
    fn a_kickoff_brings_the_mirror_up_to_date() {
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let (_h, start) = heap(&d, 1, 8, 1);
        let make: unsafe extern "system" fn(*mut c_void, *const crate::xs::views::SamplerDesc, u64) = call(d.as_raw(), "CreateSampler");
        let linear =
            crate::xs::views::SamplerDesc { filter: 0x15, address: [1, 1, 1], max_anisotropy: 1, max_lod: 15.0, ..Default::default() };
        let (q, a, f) = (queue(&d, 0), allocator(&d, 0), fence(&d));
        let l = list(&d, 0, &a);
        execute(&q, &[&l]);
        // SAFETY: CreateSampler's shape, on a slot of the heap.
        unsafe { make(d.as_raw(), &linear, start + 16) };
        simple(&l, "KickoffX");
        assert_ne!(b.remap_entry(b.resolve_sampler(start + 16)), NONE);
        signal(&q, &f, 1);
        assert_eq!(close(&l), S_OK);
        wait_cpu(&f, 1);
    }

    /// A list's root arguments and heaps, set through its methods as a title sets them, become the
    /// user SGPRs a program's root layout names and `b1`'s resolved tables.
    #[test]
    fn root_arguments_bind_through_the_binding_contract() {
        use crate::xs::binder::Arg;
        use xsemu_shader::container::native::{HwStage, RootParam, RootType};
        let Some(d) = title_device() else { return };
        let b = bindless(&d);
        let (_rh, resources) = heap(&d, 0, 16, 1);
        let (_sh, samplers) = heap(&d, 1, 16, 1);
        let create: unsafe extern "system" fn(*mut c_void, u32, *const u8, usize, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateRootSignature");
        let signature = |bytes: &[u8]| {
            let mut out = std::ptr::null_mut();
            // SAFETY: CreateRootSignature's shape; the blob is kept, not parsed.
            assert_eq!(unsafe { create(d.as_raw(), 0, bytes.as_ptr(), bytes.len(), &crate::xs::abi::IID_ROOT_SIGNATURE, &mut out) }, S_OK);
            // SAFETY: the reference it gave.
            unsafe { Unknown::from_raw(out) }.unwrap()
        };
        let (one, two) = (signature(b"DXBC one"), signature(b"DXBC two"));
        let a = allocator(&d, 0);
        let l = list(&d, 0, &a);
        let raw = l.as_raw();
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
        let set_heaps: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) = call(raw, "SetDescriptorHeaps");
        let set_table: unsafe extern "system" fn(*mut c_void, u32, u64) = call(raw, "SetComputeRootDescriptorTable");
        let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) = call(raw, "SetComputeRoot32BitConstants");
        let set_cbv: unsafe extern "system" fn(*mut c_void, u32, u64) = call(raw, "SetComputeRootConstantBufferView");
        let heaps = [_rh.as_raw(), _sh.as_raw()];
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            set_signature(raw, one.as_raw());
            set_heaps(raw, 2, heaps.as_ptr());
            set_table(raw, 0, resources + 2 * 32);
            set_table(raw, 1, samplers + 3 * 16);
            set_constants(raw, 2, 2, [11, 12].as_ptr(), 1);
            set_cbv(raw, 3, 0x1_2345_6780);
        }
        let layout = [
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 0, slot: 0 },
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 1, slot: 1 },
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 3, base_register: 0, user_data: 2, slot: 2 },
            RootParam { root: RootType::Descriptor, table_offset_dwords: 0, sgprs: 2, base_register: 0, user_data: 5, slot: 3 },
            RootParam { root: RootType::ResourceHeap, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 7, slot: 4 },
        ];
        // SAFETY: a live list of ours.
        let rec = unsafe { crate::xs::list::recorder(raw) }.unwrap();
        let (user, bound) = rec.bind(true, &layout, HwStage::Cs, &[], &[], &[]).unwrap();
        assert_eq!(user[..8], [(resources + 64) as u32, (samplers + 48) as u32, 0, 11, 12, 0x2345_6780, 1, resources as u32]);
        assert_eq!(
            [u64::from(user[0]), u64::from(user[1]), u64::from(user[7])],
            [resources + 64, samplers + 48, resources],
            "a table's one dword is its whole address"
        );
        assert_eq!(bound.tables[..3], [b.resolve(resources + 64), b.resolve_sampler(samplers + 48), UNRESOLVED]);
        assert_ne!(bound.tables[0], UNRESOLVED);
        assert_ne!(bound.tables[1], UNRESOLVED);
        assert_eq!(bound.null_write_view, b.bindings().null_write_view);

        // SAFETY: as above.
        unsafe { set_signature(raw, one.as_raw()) };
        assert!(rec.bind(true, &layout, HwStage::Cs, &[], &[], &[]).unwrap().1.tables[0] != UNRESOLVED, "the same signature keeps them");
        // SAFETY: as above.
        unsafe { set_signature(raw, two.as_raw()) };
        let mut cleared = true;
        rec.roots(|r| cleared = r.compute.get(0) == &Arg::Unset && r.resource_heap == resources);
        assert!(cleared, "another signature drops the arguments, not the heaps");
        assert_eq!(close(&l), S_OK);
    }

    /// The point where a title's descriptor writes reach the host: an empty submit.
    fn submit(d: &Unknown) {
        super::resources::run(d, super::resources::DIRECT, |_| {});
    }
}

/// The device's own methods beyond creating queues, lists and views: heaps and what is placed in
/// them, layouts and footprints, queries, signatures, residency and the console's own queries.
mod device_family {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

    use super::resources::{DIRECT, DMA, buffer, committed, gpu_address, map, run, transition};
    use super::*;
    use crate::xs::abi::{IID_COMMAND_SIGNATURE, IID_HEAP, IID_QUERY_HEAP, IID_RESOURCE};
    use crate::xs::com::{DXGI_ERROR_UNSUPPORTED, E_NOTIMPL};
    use crate::xs::device::{HardwareConfiguration, ResourceDesc1, SERIES_S};

    fn texture(size: u32) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size),
            Height: size,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }

    #[test]
    fn custom_heap_properties_come_back_through_the_callers_buffer() {
        let Some(d) = title_device() else { return };
        type F = unsafe extern "system" fn(*mut D3D12_HEAP_PROPERTIES, *mut c_void, u32, u32) -> *mut D3D12_HEAP_PROPERTIES;
        let f: F = call(d.as_raw(), "GetCustomHeapProperties");
        let mut props = D3D12_HEAP_PROPERTIES::default();
        // SAFETY: the console's shape: the return buffer, then the device.
        let ret = unsafe { f(&mut props, d.as_raw(), 0, D3D12_HEAP_TYPE_UPLOAD.0 as u32) };
        assert_eq!(ret, &raw mut props);
        assert_eq!(props.Type, D3D12_HEAP_TYPE_CUSTOM);
        assert_eq!(props.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
        assert_eq!(props.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
        assert_eq!((props.CreationNodeMask, props.VisibleNodeMask), (1, 1));
        // SAFETY: as above.
        unsafe { f(&mut props, d.as_raw(), 0, D3D12_HEAP_TYPE_DEFAULT.0 as u32) };
        assert_eq!(props.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE);
    }

    #[test]
    fn allocation_info_answers_for_each_resource() {
        let Some(d) = title_device() else { return };
        type F = unsafe extern "system" fn(
            *mut D3D12_RESOURCE_ALLOCATION_INFO,
            *mut c_void,
            u32,
            u32,
            *const ResourceDesc1,
            *mut D3D12_RESOURCE_ALLOCATION_INFO1,
        ) -> *mut D3D12_RESOURCE_ALLOCATION_INFO;
        let f: F = call(d.as_raw(), "GetResourceAllocationInfo2");
        // SAFETY: plain data.
        let mut descs: [ResourceDesc1; 2] = unsafe { std::mem::zeroed() };
        descs[0].desc = buffer(0x3000);
        descs[1].desc = texture(64);
        let mut info = D3D12_RESOURCE_ALLOCATION_INFO::default();
        let mut each = [D3D12_RESOURCE_ALLOCATION_INFO1::default(); 2];
        // SAFETY: the console's shape, with two descriptions and two out entries.
        let ret = unsafe { f(&mut info, d.as_raw(), 0, 2, descs.as_ptr(), each.as_mut_ptr()) };
        assert_eq!(ret, &raw mut info);
        assert!(each[0].SizeInBytes >= 0x3000 && each[1].SizeInBytes >= 64 * 64 * 4, "{each:?}");
        assert!(each[1].Offset >= each[0].SizeInBytes);
        assert!(info.SizeInBytes >= each[1].Offset + each[1].SizeInBytes);
    }

    #[test]
    fn textures_are_sized_as_the_console_lays_them_out() {
        use crate::formats::xg_layout::Desc;
        let Some(d) = title_device() else { return };
        type F = unsafe extern "system" fn(
            *mut D3D12_RESOURCE_ALLOCATION_INFO,
            *mut c_void,
            u32,
            u32,
            *const D3D12_RESOURCE_DESC,
            *mut D3D12_RESOURCE_ALLOCATION_INFO1,
        ) -> *mut D3D12_RESOURCE_ALLOCATION_INFO;
        let f: F = call(d.as_raw(), "GetResourceAllocationInfo1");
        let bc1 =
            D3D12_RESOURCE_DESC { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_BC1_UNORM, MipLevels: 0, ..texture(256) };
        let depth = D3D12_RESOURCE_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_D32_FLOAT,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            ..texture(64)
        };
        let descs = [texture(64), bc1, depth];
        let mut info = D3D12_RESOURCE_ALLOCATION_INFO::default();
        let mut each = [D3D12_RESOURCE_ALLOCATION_INFO1::default(); 3];
        // SAFETY: the console's shape, with three descriptions and three out entries.
        unsafe { f(&mut info, d.as_raw(), 0, 3, descs.as_ptr(), each.as_mut_ptr()) };
        let console = |width: u64, mips: u16, format: u32| {
            let desc = Desc {
                dimension: 3,
                alignment: 0,
                width,
                height: width as u32,
                slices: 1,
                mips,
                format,
                samples: 1,
                quality: 0,
                layout: 0,
                flags: 0,
            };
            let s = crate::formats::xg_layout::Surface::from_desc(&desc, crate::formats::xg_layout::Hardware::Lockhart).unwrap();
            (s.size(), s.alignment())
        };
        assert_eq!((each[0].SizeInBytes, each[0].Alignment), console(64, 1, 28));
        assert_eq!((each[1].SizeInBytes, each[1].Alignment), console(256, 9, 71));
        assert_eq!(each[1].Offset, each[0].SizeInBytes.next_multiple_of(each[1].Alignment));
        let planes = crate::xs::states::depth_stencil_size(crate::xs::resource::console_desc(&depth));
        assert_eq!(
            Some((each[2].SizeInBytes, each[2].Alignment)),
            planes,
            "a depth target outside the console's layouts is its planes' size"
        );
        assert_eq!(info.SizeInBytes, (each[2].Offset + each[2].SizeInBytes).next_multiple_of(info.Alignment));
    }

    #[test]
    fn a_multisampled_texture_outside_the_console_layouts_is_host_sized_by_policy() {
        let Some(d) = title_device() else { return };
        type F = unsafe extern "system" fn(
            *mut D3D12_RESOURCE_ALLOCATION_INFO,
            *mut c_void,
            u32,
            u32,
            *const D3D12_RESOURCE_DESC,
        ) -> *mut D3D12_RESOURCE_ALLOCATION_INFO;
        let f: F = call(d.as_raw(), "GetResourceAllocationInfo");
        const NOTE: &str = "ID3D12Device::GetResourceAllocationInfo (a GPU-only multisampled texture, host-sized)";
        let noted = || crate::xs::failures::notes().into_iter().find(|n| n.0 == NOTE).map_or(0, |n| n.1);
        let notes = noted();
        let msaa = D3D12_RESOURCE_DESC {
            Width: 1,
            Height: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 4, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..texture(64)
        };
        let mut info = D3D12_RESOURCE_ALLOCATION_INFO::default();
        // SAFETY: the console's shape, with one description.
        unsafe { f(&mut info, d.as_raw(), 0, 1, &msaa) };
        // SAFETY: a valid device and description.
        let host = unsafe { crate::xs::entry::device().unwrap().inner.gpu.device.GetResourceAllocationInfo(0, &[msaa]) };
        assert_eq!((info.SizeInBytes, info.Alignment), (host.SizeInBytes, host.Alignment));
        assert!(noted() > notes, "noted, which is instead of failing");
    }

    #[test]
    fn copyable_footprints_fill_whichever_arrays_the_title_passes() {
        let Some(d) = title_device() else { return };
        type F = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_RESOURCE_DESC,
            u32,
            u32,
            u64,
            *mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            *mut u32,
            *mut u64,
            *mut u64,
        );
        let f: F = call(d.as_raw(), "GetCopyableFootprints");
        let desc = D3D12_RESOURCE_DESC { MipLevels: 2, ..texture(64) };
        let mut layouts = [D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); 2];
        let (mut rows, mut row_bytes, mut total) = ([0u32; 2], [0u64; 2], 0u64);
        // SAFETY: the method's shape, with two entries in each array.
        unsafe { f(d.as_raw(), &desc, 0, 2, 0x1000, layouts.as_mut_ptr(), rows.as_mut_ptr(), row_bytes.as_mut_ptr(), &mut total) };
        assert_eq!(rows, [64, 32]);
        assert_eq!(row_bytes, [256, 128]);
        assert_eq!(layouts[0].Offset, 0x1000);
        assert_eq!(layouts[0].Footprint.RowPitch, 256);
        assert!(total >= 64 * 256 + 32 * 128);
        let mut alone = 0u64;
        // SAFETY: as above, with only the total asked for.
        unsafe { f(d.as_raw(), &desc, 0, 2, 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut alone) };
        assert_eq!(alone, total);
    }

    fn create_heap(d: &Unknown, size: u64) -> Unknown {
        let f: Create3 = call(d.as_raw(), "CreateHeap");
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: size,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            ..Default::default()
        };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateHeap's shape.
        take(unsafe { f(d.as_raw(), (&raw const desc).cast(), &IID_HEAP, &mut out) }, out)
    }

    type Placed = unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        u64,
        *const D3D12_RESOURCE_DESC,
        u32,
        *const c_void,
        *const Guid,
        *mut *mut c_void,
    ) -> Hresult;

    #[test]
    fn resources_placed_in_a_heap_take_its_memory_at_their_offset() {
        let Some(d) = title_device() else { return };
        let heap = create_heap(&d, 0x2_0000);
        let get: unsafe extern "system" fn(*mut c_void, *mut D3D12_HEAP_DESC) = call(heap.as_raw(), "GetDesc");
        let mut desc = D3D12_HEAP_DESC::default();
        // SAFETY: GetDesc's shape: the out pointer after the heap.
        unsafe { get(heap.as_raw(), &mut desc) };
        assert_eq!(desc.SizeInBytes, 0x2_0000);
        let f: Placed = call(d.as_raw(), "CreatePlacedResource");
        let place = |offset: u64, width: u64| {
            let mut out = std::ptr::null_mut();
            // SAFETY: CreatePlacedResource's shape.
            let hr = unsafe { f(d.as_raw(), heap.as_raw(), offset, &buffer(width), 0, std::ptr::null(), &IID_RESOURCE, &mut out) };
            (hr, out)
        };
        let (hr, out) = place(0, 0x1_0000);
        if hr == E_NOTIMPL {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        }
        let first = take(hr, out);
        let (hr, out) = place(0x1_0000, 0x1_0000);
        let second = take(hr, out);
        assert_eq!(gpu_address(&second) - gpu_address(&first), 0x1_0000);
        assert_eq!(place(0x1_0000, 0x1_0001).0, E_INVALIDARG);
    }

    #[test]
    fn timestamps_resolve_into_a_buffer_in_order() {
        let Some(d) = title_device() else { return };
        let f: Create3 = call(d.as_raw(), "CreateQueryHeap");
        let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 1 };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateQueryHeap's shape.
        let heap = take(unsafe { f(d.as_raw(), (&raw const desc).cast(), &IID_QUERY_HEAP, &mut out) }, out);
        let readback = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(16), 0x400);
        run(&d, DIRECT, |l| {
            let end: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32) = call(l.as_raw(), "EndQuery");
            let resolve: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *mut c_void, u64) =
                call(l.as_raw(), "ResolveQueryData");
            let timestamp = D3D12_QUERY_TYPE_TIMESTAMP.0 as u32;
            // SAFETY: the methods' shapes, on our heap and buffer.
            unsafe {
                end(l.as_raw(), heap.as_raw(), timestamp, 0);
                end(l.as_raw(), heap.as_raw(), timestamp, 1);
                resolve(l.as_raw(), heap.as_raw(), timestamp, 0, 2, readback.as_raw(), 0);
            }
        });
        // SAFETY: a mapped readback buffer of two values.
        let t = unsafe { std::slice::from_raw_parts(map(&readback).cast::<u64>(), 2) };
        assert!(t[0] != 0 && t[1] >= t[0], "{t:?}");
    }

    fn query_heap(d: &Unknown, kind: i32, count: u32) -> Unknown {
        let f: Create3 = call(d.as_raw(), "CreateQueryHeap");
        let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE(kind), Count: count, NodeMask: 1 };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateQueryHeap's shape.
        take(unsafe { f(d.as_raw(), (&raw const desc).cast(), &IID_QUERY_HEAP, &mut out) }, out)
    }

    type Query = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32);
    type Resolve = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *mut c_void, u64);

    /// The console's heap types the host lacks: no-sync timestamps and occlusion on a direct list,
    /// DMA timestamps (with and without sync) on a DMA list.
    #[test]
    fn the_consoles_own_query_heaps_resolve() {
        let Some(d) = title_device() else { return };
        let (timestamp, occlusion) = (D3D12_QUERY_TYPE_TIMESTAMP.0 as u32, D3D12_QUERY_TYPE_OCCLUSION.0 as u32);
        let host = crate::xs::entry::device().unwrap().inner.gpu.device.clone();
        let dma = crate::xs::timing::copy_queue_timestamps(&host);
        for (list, kinds) in [(DIRECT, [10, 10]), (DMA, [7, 11])].into_iter().filter(|&(list, _)| list == DIRECT || dma) {
            let heaps = kinds.map(|k| query_heap(&d, k, 2));
            let readback = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(32), 0x400);
            run(&d, list, |l| {
                let (end, resolve): (Query, Resolve) = (call(l.as_raw(), "EndQuery"), call(l.as_raw(), "ResolveQueryData"));
                for (i, heap) in heaps.iter().enumerate() {
                    // SAFETY: the methods' shapes, on our heaps and buffer.
                    unsafe {
                        end(l.as_raw(), heap.as_raw(), timestamp, 0);
                        end(l.as_raw(), heap.as_raw(), timestamp, 1);
                        resolve(l.as_raw(), heap.as_raw(), timestamp, 0, 2, readback.as_raw(), 16 * i as u64);
                    }
                }
            });
            // SAFETY: a mapped readback buffer of four values.
            let t = unsafe { std::slice::from_raw_parts(map(&readback).cast::<u64>(), 4) };
            assert!(t[0] != 0 && t[1] >= t[0] && t[2] != 0 && t[3] >= t[2], "list {list}: {t:?}");
        }

        let heap = query_heap(&d, 9, 1);
        let readback = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(8), 0x400);
        // SAFETY: a mapped readback buffer, seeded so the resolve shows.
        unsafe { map(&readback).cast::<u64>().write(u64::MAX) };
        run(&d, DIRECT, |l| {
            let (begin, end, resolve): (Query, Query, Resolve) =
                (call(l.as_raw(), "BeginQuery"), call(l.as_raw(), "EndQuery"), call(l.as_raw(), "ResolveQueryData"));
            // SAFETY: the methods' shapes, on our heap and buffer.
            unsafe {
                begin(l.as_raw(), heap.as_raw(), occlusion, 0);
                end(l.as_raw(), heap.as_raw(), occlusion, 0);
                resolve(l.as_raw(), heap.as_raw(), occlusion, 0, 1, readback.as_raw(), 0);
            }
        });
        // SAFETY: a mapped readback buffer.
        assert_eq!(unsafe { map(&readback).cast::<u64>().read() }, 0, "no draws, no samples");

        let f: Create3 = call(d.as_raw(), "CreateQueryHeap");
        let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE(8), Count: 1, NodeMask: 1 };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateQueryHeap's shape, with a type the console doesn't name.
        assert_eq!(unsafe { f(d.as_raw(), (&raw const desc).cast(), &IID_QUERY_HEAP, &mut out) }, E_NOTIMPL);
    }

    /// Driver hints and performance counters record nothing, and the list's work around them runs.
    #[test]
    fn driver_hints_and_counters_record_nothing() {
        let Some(d) = title_device() else { return };
        let (src, dst) =
            (committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3), committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400));
        // SAFETY: a mapped upload buffer.
        unsafe { std::ptr::write_bytes(map(&src), 0x5a, 256) };
        run(&d, DIRECT, |l| {
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) =
                call(l.as_raw(), "CopyBufferRegion");
            for name in ["DriverHintX", "StartCountersX", "SampleCountersX", "StopCountersX"] {
                let f: unsafe extern "system" fn(*mut c_void, u64, u64, u64) -> u64 = call(l.as_raw(), name);
                // SAFETY: the method ignores what follows the object.
                assert_eq!(unsafe { f(l.as_raw(), 1, 0, 0) }, 0, "{name}");
            }
            // SAFETY: CopyBufferRegion's shape, on our buffers.
            unsafe { copy(l.as_raw(), dst.as_raw(), 0, src.as_raw(), 0, 256) };
        });
        // SAFETY: a mapped readback buffer.
        assert!(unsafe { std::slice::from_raw_parts(map(&dst), 256) }.iter().all(|&b| b == 0x5a));
    }

    /// Predication on a zero value skips the copy after it; on a non-zero value the copy runs, and a
    /// null buffer turns it off.
    #[test]
    fn predication_skips_work_while_its_value_is_zero() {
        let Some(d) = title_device() else { return };
        let (src, dst) =
            (committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3), committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(384), 0x400));
        let predicate = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(16), 0xac3);
        // SAFETY: mapped upload buffers.
        unsafe {
            std::ptr::write_bytes(map(&src), 0x3c, 256);
            std::ptr::copy_nonoverlapping([1u64, 0].as_ptr(), map(&predicate).cast::<u64>(), 2);
        }
        run(&d, DIRECT, |l| {
            let set: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, i32) = call(l.as_raw(), "SetPredication");
            let perfect: unsafe extern "system" fn(*mut c_void, i32) = call(l.as_raw(), "SetPerfectOcclusionQueriesX");
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) =
                call(l.as_raw(), "CopyBufferRegion");
            let equal_zero = D3D12_PREDICATION_OP_EQUAL_ZERO.0;
            // SAFETY: the methods' shapes, on our buffers.
            unsafe {
                perfect(l.as_raw(), 1);
                set(l.as_raw(), predicate.as_raw(), 8, equal_zero);
                copy(l.as_raw(), dst.as_raw(), 0, src.as_raw(), 0, 128);
                set(l.as_raw(), predicate.as_raw(), 0, equal_zero);
                copy(l.as_raw(), dst.as_raw(), 128, src.as_raw(), 0, 128);
                set(l.as_raw(), std::ptr::null_mut(), 0, equal_zero);
                copy(l.as_raw(), dst.as_raw(), 256, src.as_raw(), 0, 128);
            }
        });
        // SAFETY: a mapped readback buffer.
        let out = unsafe { std::slice::from_raw_parts(map(&dst), 384) };
        assert!(out[..128].iter().all(|&b| b == 0), "skipped while the value is zero");
        assert!(out[128..].iter().all(|&b| b == 0x3c), "run while it isn't, and with predication off");
    }

    /// A list executed while open goes on in a new host list, which keeps the predicate set.
    #[test]
    fn predication_holds_across_an_open_list_executed() {
        let Some(d) = title_device() else { return };
        let (src, dst) =
            (committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3), committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400));
        let predicate = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(8), 0xac3);
        // SAFETY: mapped upload buffers.
        unsafe {
            std::ptr::write_bytes(map(&src), 0x3c, 256);
            map(&predicate).cast::<u64>().write(0);
        }
        let (q, a, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let l = list(&d, DIRECT, &a);
        let set: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, i32) = call(l.as_raw(), "SetPredication");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(l.as_raw(), "CopyBufferRegion");
        // SAFETY: the methods' shapes, on our buffers.
        unsafe { set(l.as_raw(), predicate.as_raw(), 0, D3D12_PREDICATION_OP_EQUAL_ZERO.0) };
        execute(&q, &[&l]);
        // SAFETY: as above.
        unsafe { copy(l.as_raw(), dst.as_raw(), 0, src.as_raw(), 0, 256) };
        assert_eq!(close(&l), S_OK);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer.
        assert!(unsafe { std::slice::from_raw_parts(map(&dst), 256) }.iter().all(|&b| b == 0), "the copy after the execute is skipped");
    }

    type Write32 = unsafe extern "system" fn(*mut c_void, u64, u32, u32, u32);
    type Write64 = unsafe extern "system" fn(*mut c_void, u64, u64, u32, u32);

    /// Every write lands in its word: bottom and top of pipe, bottom of shader, on both list classes.
    #[test]
    fn labels_are_written_into_title_buffers() {
        let Some(d) = title_device() else { return };
        let labels = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(64), 0x400);
        let at = gpu_address(&labels);
        run(&d, DIRECT, |l| {
            let (w32, w64): (Write32, Write64) =
                (call(l.as_raw(), "Write32BitValueBottomOfPipeX"), call(l.as_raw(), "Write64BitValueBottomOfPipeX"));
            let (t32, t64): (Write32, Write64) =
                (call(l.as_raw(), "Write32BitValueTopOfPipeX"), call(l.as_raw(), "Write64BitValueTopOfPipeX"));
            let shader: Write32 = call(l.as_raw(), "Write32BitValueBottomOfShaderX");
            // SAFETY: the methods' shapes, into our buffer.
            unsafe {
                w32(l.as_raw(), at, 0x11, 0, 0);
                w64(l.as_raw(), at + 8, 0x2222_0000_3333, 0, 0);
                t32(l.as_raw(), at + 16, 0x44, 0, 0);
                t64(l.as_raw(), at + 24, 0x5555_0000_6666, 0, 0);
                shader(l.as_raw(), at + 32, 0x77, 0, 0);
            }
        });
        run(&d, DMA, |l| {
            let w64: Write64 = call(l.as_raw(), "Write64BitValueBottomOfPipeX");
            // SAFETY: as above.
            unsafe { w64(l.as_raw(), at + 40, 0x8888_0000_9999, 0, 0) };
        });
        // SAFETY: a mapped readback buffer of six words.
        let got = unsafe { std::slice::from_raw_parts(map(&labels).cast::<u64>(), 6) };
        assert_eq!(got, [0x11, 0x2222_0000_3333, 0x44, 0x5555_0000_6666, 0x77, 0x8888_0000_9999]);
    }

    /// The PC's `WriteBufferImmediate` writes each of its words like the console's labels, in any
    /// mode and with no modes given; a mode D3D12 doesn't have writes nothing.
    #[test]
    fn write_buffer_immediate_writes_each_word() {
        let Some(d) = title_device() else { return };
        let words = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(64), 0x400);
        let at = gpu_address(&words);
        // SAFETY: a mapped readback buffer of 64 bytes, which the GPU writes none of yet.
        unsafe { std::ptr::write_bytes(map(&words), 0, 64) };
        type Immediate = unsafe extern "system" fn(*mut c_void, u32, *const [u64; 2], *const u32);
        // `D3D12_WRITEBUFFERIMMEDIATE_PARAMETER`: the address, then the value in the low half of the next 8 bytes.
        let param = |dest: u64, value: u32| [dest, u64::from(value)];
        run(&d, DIRECT, |l| {
            let w: Immediate = call(l.as_raw(), "WriteBufferImmediate");
            let three = [param(at, 0x11), param(at + 4, 0x22), param(at + 8, 0x33)];
            let modes = [0u32, 1, 2];
            let bad = [param(at + 16, 0x44)];
            // SAFETY: the method's shape, into our buffer.
            unsafe {
                w(l.as_raw(), 3, three.as_ptr(), modes.as_ptr());
                w(l.as_raw(), 1, [param(at + 12, 0x55)].as_ptr(), std::ptr::null());
                w(l.as_raw(), 1, bad.as_ptr(), [7u32].as_ptr());
            }
        });
        // SAFETY: a mapped readback buffer of five dwords.
        let got = unsafe { std::slice::from_raw_parts(map(&words).cast::<u32>(), 5) };
        assert_eq!(got, [0x11, 0x22, 0x33, 0x55, 0], "each word, and none for a mode D3D12 doesn't have");
    }

    /// A GPU timestamp flag writes the GPU's timestamp instead of the value, in either encoding; the
    /// system clock's flags, and flags that ask for two things, write nothing.
    #[test]
    fn timestamps_are_written_after_the_work_before_them() {
        let Some(d) = title_device() else { return };
        let stamps = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(64), 0x400);
        let at = gpu_address(&stamps);
        // SAFETY: a mapped readback buffer of eight words; the GPU writes none of them yet.
        unsafe { (0..3).for_each(|i| map(&stamps).cast::<u64>().add(2 + i).write(0x5a5a)) };
        for (i, flags) in [1u32, 4, 2, 8, 5].into_iter().enumerate() {
            run(&d, DIRECT, |l| {
                let w64: Write64 = call(l.as_raw(), "Write64BitValueBottomOfPipeX");
                // SAFETY: the method's shape, into our buffer.
                unsafe { w64(l.as_raw(), at + 8 * i as u64, 0x1234, 0, flags) };
            });
        }
        // SAFETY: a mapped readback buffer of five words.
        let got = unsafe { std::slice::from_raw_parts(map(&stamps).cast::<u64>(), 5) };
        assert!(got[..2].iter().all(|&t| t != 0 && t != 0x1234), "{got:x?}");
        assert!(got[0] <= got[1], "in submit order: {got:x?}");
        assert_eq!(got[2..], [0x5a5a; 3], "the system clock's flags, and two flags at once");
    }

    #[test]
    fn dma_lists_write_timestamps_where_the_host_times_copy_queues() {
        let Some(d) = title_device() else { return };
        let Some(host) = super::super::entry::tests::host_device() else { return };
        if !crate::xs::timing::copy_queue_timestamps(&host) {
            skip("this host has no timestamps on copy queues");
            return;
        }
        let stamps = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(64), 0x400);
        let at = gpu_address(&stamps);
        run(&d, DMA, |l| {
            let w64: Write64 = call(l.as_raw(), "Write64BitValueBottomOfPipeX");
            // SAFETY: the method's shape, into our buffer.
            unsafe { w64(l.as_raw(), at, 0, 0, 1) };
        });
        // SAFETY: a mapped readback buffer.
        assert_ne!(unsafe { map(&stamps).cast::<u64>().read() }, 0);
    }

    /// A word in title memory no buffer covers is written through the memory seen as a heap.
    #[test]
    fn labels_are_written_into_plain_title_memory() {
        let Some(d) = title_device() else { return };
        let mut region = xsemu_memory::Region::reserve(None, 0x10000, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, 0x10000, xsemu_memory::Protect::ReadWrite).unwrap();
        let dev = &crate::xs::entry::device().unwrap().inner;
        if dev.chunks.open(&dev.gpu.device, &dev.bindless, region.base(), 8).is_err() {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        }
        run(&d, DIRECT, |l| {
            let w64: Write64 = call(l.as_raw(), "Write64BitValueBottomOfPipeX");
            // SAFETY: the method's shape, into our committed region.
            unsafe { w64(l.as_raw(), region.base() + 0x100, 0xabcd_0000_1234, 0, 0) };
        });
        // SAFETY: the region's committed pages.
        assert_eq!(unsafe { ((region.base() + 0x100) as *const u64).read_volatile() }, 0xabcd_0000_1234);
    }

    /// An allocation made again at the base of one released while something still holds the chunk opened over it
    /// opens as a chunk of its own, never the released allocation's heap.
    #[test]
    fn an_allocation_made_again_at_a_released_base_opens_as_a_chunk_of_its_own() {
        use xsemu_memory::{Protect, Region};
        use xsemu_telemetry::Owner;
        let Some(_d) = title_device() else { return };
        let dev = &crate::xs::entry::device().unwrap().inner;
        let mut first = Region::reserve(None, 0x20000, Owner::TitleGraphics).unwrap();
        first.commit(0, 0x20000, Protect::ReadWrite).unwrap();
        let base = first.base();
        let Ok((held, _)) = dev.chunks.open(&dev.gpu.device, &dev.bindless, base, 8) else {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        };
        drop(first);
        let Ok(mut again) = Region::reserve(Some(base), 0x10000, Owner::TitleGraphics) else { return };
        again.commit(0, 0x10000, Protect::ReadWrite).unwrap();
        let opened = dev.chunks.open(&dev.gpu.device, &dev.bindless, base, 8);
        let fresh = opened.as_ref().ok().map(|(c, _)| !std::sync::Arc::ptr_eq(c, &held));
        let size = opened.as_ref().ok().map(|(c, _)| c.size);
        let mapped_before = dev.bindless.lookup(base) != crate::xs::bindless::Entry::UNMAPPED;
        drop(held);
        let mapped_after = dev.bindless.lookup(base) != crate::xs::bindless::Entry::UNMAPPED;
        drop(opened);
        drop(again);
        assert_eq!(fresh, Some(true), "a chunk of its own, not the released allocation's");
        assert_eq!(size, Some(0x10000));
        assert!(mapped_before, "the new chunk's pages are in the directory");
        assert!(mapped_after, "and stay there once the released allocation's chunk goes");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Title memory the host can't open as a heap, an allocation partly reserved or with a page of another protection,
    /// is refused before the host is asked, so the host reports no error.
    #[test]
    fn an_allocation_not_committed_and_writable_throughout_is_refused_before_the_host_is_asked() {
        use xsemu_memory::{Protect, Region};
        use xsemu_telemetry::Owner;
        let Some(_d) = title_device() else { return };
        let dev = &crate::xs::entry::device().unwrap().inner;
        let mut partly = Region::reserve(None, 0x20000, Owner::TitleGraphics).unwrap();
        partly.commit(0, 0x1_1000, Protect::ReadWrite).unwrap();
        assert!(dev.chunks.open(&dev.gpu.device, &dev.bindless, partly.base(), 8).is_err(), "partly reserved");
        let mut mixed = Region::reserve(None, 0x20000, Owner::TitleGraphics).unwrap();
        mixed.commit(0, 0x20000, Protect::ReadWrite).unwrap();
        mixed.protect(0x1_0000, 0x1000, Protect::Read).unwrap();
        assert!(dev.chunks.open(&dev.gpu.device, &dev.bindless, mixed.base(), 8).is_err(), "a read-only page");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Title memory an open chunk's allocation holds is found in that chunk, without asking the host
    /// where the allocation starts; past its end, after the title releases address space until the
    /// host is asked again, and once it's closed, there's none.
    #[test]
    fn an_open_allocation_chunk_answers_for_its_addresses() {
        let Some(_d) = title_device() else { return };
        let mut region = xsemu_memory::Region::reserve(None, 0x20000, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, 0x20000, xsemu_memory::Protect::ReadWrite).unwrap();
        let dev = &crate::xs::entry::device().unwrap().inner;
        let Ok((chunk, into)) = dev.chunks.open(&dev.gpu.device, &dev.bindless, region.base() + 0x100, 8) else {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        };
        assert_eq!(into, 0x100);
        // Any release in the process (another test's, run in parallel) makes the open chunks answer
        // nothing until they are asked again, as a title's own release would. So each answer is
        // checked only when no release came between the open that confirmed the chunk and the
        // answer; otherwise the chunk is asked again.
        let holding_after_open = |at: u64| {
            for _ in 0..100 {
                let before = xsemu_memory::releases();
                dev.chunks.open(&dev.gpu.device, &dev.bindless, at, 8).unwrap();
                let holding = dev.chunks.allocation_holding(region.base() + 0x1_8000);
                if xsemu_memory::releases() == before {
                    return holding;
                }
            }
            panic!("releases elsewhere never paused long enough to ask");
        };
        assert_eq!(holding_after_open(region.base() + 0x100), Some(region.base()));
        let (again, at) = dev.chunks.open(&dev.gpu.device, &dev.bindless, region.base() + 0x1_8000, 8).unwrap();
        assert!(std::sync::Arc::ptr_eq(&chunk, &again), "the same chunk");
        assert_eq!(at, 0x1_8000);
        assert_ne!(dev.chunks.allocation_holding(region.base() + 0x20000), Some(region.base()), "past the allocation");
        xsemu_memory::released();
        assert_eq!(dev.chunks.allocation_holding(region.base() + 0x100), None, "after a release, until asked again");
        let (third, _) = dev.chunks.open(&dev.gpu.device, &dev.bindless, region.base() + 0x100, 8).unwrap();
        assert!(std::sync::Arc::ptr_eq(&chunk, &third), "still the same allocation");
        assert_eq!(holding_after_open(region.base() + 0x100), Some(region.base()));
        drop((chunk, again, third));
        assert_eq!(dev.chunks.allocation_holding(region.base()), None, "a closed chunk");
    }

    /// A section is opened a window at a time: the grid lines around what's asked, a window that
    /// already covers a range answers for it, and a range across a grid line gets a window over
    /// both sides. Two windows holding the same title page leave it to whichever drops last.
    #[test]
    fn a_section_opens_as_windows_of_what_resources_need() {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::*;
        use xsemu_memory::sections::{self, Section};

        let window = crate::xs::resource::window_grid();

        let Some(_d) = title_device() else { return };
        let total = 3 * window;
        // SAFETY: a pagefile section and a view of all of it, ours.
        let (section, base) = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE | SEC_COMMIT, 0, total as u32, None).unwrap();
            let view = MapViewOfFile3(section, None, None, 0, total as usize, VIRTUAL_ALLOCATION_TYPE(0), PAGE_READWRITE.0, None);
            assert!(!view.Value.is_null());
            (section, view.Value as u64)
        };
        let s = Section { id: base, handle: section.0 as isize, size: total };
        assert!(sections::insert(base, total, s, 0));
        let dev = &crate::xs::entry::device().unwrap().inner;
        let open = |at: u64, len: u64| dev.chunks.open(&dev.gpu.device, &dev.bindless, base + at, len);
        let Ok((first, into)) = open(window + 0x100, 8) else {
            skip("this host's D3D12 cannot open a section as a heap");
            return;
        };
        assert_eq!((first.size, into), (window, 0x100), "one window, from its grid line");
        let (across, into) = open(2 * window - 0x1000, 0x2000).unwrap();
        assert_eq!((across.size, into), (2 * window, window - 0x1000), "both windows the range crosses");
        assert!(!std::sync::Arc::ptr_eq(&first, &across));
        let (again, into) = open(2 * window + 0x100, 8).unwrap();
        assert!(std::sync::Arc::ptr_eq(&across, &again), "an open window that covers it");
        assert_eq!(into, window + 0x100);
        let (last, into) = open(0x200, 8).unwrap();
        assert_eq!((last.size, into), (window, 0x200));
        assert!(open(total - 8, 16).is_err(), "past the section's end");

        let page = base + window;
        let held_first = first.hold(page, 0x100, 0).unwrap();
        let held_across = across.hold(page, 0x100, 0).unwrap();
        assert!(held_first.is_some() && held_across.is_some());
        drop(held_first);
        let unmapped = crate::xs::bindless::Entry::UNMAPPED;
        assert_ne!(dev.bindless.lookup(page), unmapped, "still held through the other window");
        drop(held_across);
        assert_eq!(dev.bindless.lookup(page), unmapped, "out of the directory once neither holds it");

        drop((first, across, again, last));
        // The windows' heaps go once the GPU is done with the work every queue had when they closed, which a test
        // beside this one can hold back (a wait on a word holds its queue); the host won't unmap the view until then.
        assert!(dev.chunks.settle_all(Duration::from_secs(15)), "the queues finished their work");
        sections::remove(base, total);
        // SAFETY: our view and section, no longer used.
        unsafe {
            super::unmap_retrying(|| UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void }));
            CloseHandle(section).unwrap();
        }
    }

    /// The work after a wait runs only once the word passes: 32 bits masked on a direct list, 64 on
    /// a DMA list.
    #[test]
    fn a_wait_holds_the_work_after_it_until_the_word_passes() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let Some(d) = title_device() else { return };
        for kind in [DIRECT, DMA] {
            let word = Box::new(AtomicU64::new(0x100));
            let (src, dst) =
                (committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3), committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400));
            // SAFETY: a mapped upload buffer.
            unsafe { std::ptr::write_bytes(map(&src), 0x3c, 256) };
            let (q, a, f) = (queue(&d, kind), allocator(&d, kind), fence(&d));
            let l = list(&d, kind, &a);
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) =
                call(l.as_raw(), "CopyBufferRegion");
            // SAFETY: the methods' shapes, on our word and buffers.
            unsafe {
                if kind == DIRECT {
                    let wait: unsafe extern "system" fn(*mut c_void, u64, u32, u32, u32, u32) = call(l.as_raw(), "Wait32BitValueX");
                    wait(l.as_raw(), word.as_ptr() as u64, D3D12_COMPARISON_FUNC_EQUAL.0 as u32, 1, 0xff, 0);
                } else {
                    let wait: unsafe extern "system" fn(*mut c_void, u64, u32, u64, u32) = call(l.as_raw(), "Wait64BitValueX");
                    wait(l.as_raw(), word.as_ptr() as u64, D3D12_COMPARISON_FUNC_GREATER_EQUAL.0 as u32, 0x101, 0);
                }
                copy(l.as_raw(), dst.as_raw(), 0, src.as_raw(), 0, 256);
            }
            assert_eq!(close(&l), S_OK);
            execute(&q, &[&l]);
            signal(&q, &f, 1);
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(completed(&f), 0, "list {kind}: held while the word fails");
            word.store(0x101, Ordering::Release);
            wait_cpu(&f, 1);
            // SAFETY: a mapped readback buffer.
            assert!(unsafe { std::slice::from_raw_parts(map(&dst), 256) }.iter().all(|&b| b == 0x3c), "list {kind}");
        }
    }

    /// A wait looks at the word only once the work before it is done: a write of 0 before a wait
    /// for 1 holds the work after it even though the word was 1 when the list was submitted.
    #[test]
    fn a_wait_sees_the_writes_before_it() {
        let Some(d) = title_device() else { return };
        let word = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(8), 0x400);
        let (src, dst) =
            (committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3), committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400));
        // SAFETY: mapped buffers of ours.
        unsafe {
            std::ptr::write_bytes(map(&src), 0x3c, 256);
            map(&word).cast::<u32>().write_volatile(1);
        }
        let (q, a, f, gate) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d), fence(&d));
        let queue_wait: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> Hresult = call(q.as_raw(), "Wait");
        // SAFETY: Wait's shape, on our fence.
        assert_eq!(unsafe { queue_wait(q.as_raw(), gate.as_raw(), 1) }, S_OK);
        let l = list(&d, DIRECT, &a);
        let w32: Write32 = call(l.as_raw(), "Write32BitValueBottomOfPipeX");
        let wait: unsafe extern "system" fn(*mut c_void, u64, u32, u32, u32, u32) = call(l.as_raw(), "Wait32BitValueX");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(l.as_raw(), "CopyBufferRegion");
        // SAFETY: the methods' shapes, on our word and buffers.
        unsafe {
            w32(l.as_raw(), gpu_address(&word), 0, 0, 0);
            wait(l.as_raw(), gpu_address(&word), D3D12_COMPARISON_FUNC_EQUAL.0 as u32, 1, 0, 0);
            copy(l.as_raw(), dst.as_raw(), 0, src.as_raw(), 0, 256);
        }
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        let open: unsafe extern "system" fn(*mut c_void, u64) -> Hresult = call(gate.as_raw(), "Signal");
        // SAFETY: the fence's Signal.
        assert_eq!(unsafe { open(gate.as_raw(), 1) }, S_OK);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(completed(&f), 0, "the GPU's 0 is what the wait sees");
        // SAFETY: as above.
        unsafe { map(&word).cast::<u32>().write_volatile(1) };
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer.
        assert!(unsafe { std::slice::from_raw_parts(map(&dst), 256) }.iter().all(|&b| b == 0x3c));
    }

    /// A wait on a word only the GPU sees (a default-heap buffer's) runs after this queue's work
    /// before it, and never reads the address: the word copied out after the wait holds the value
    /// written before it.
    #[test]
    fn a_wait_on_a_gpu_only_word_runs_after_the_work_before_it() {
        let Some(d) = title_device() else { return };
        let word = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer(256), 0x400);
        let (src, dst) =
            (committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3), committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400));
        // SAFETY: a mapped upload buffer.
        unsafe { std::ptr::write_bytes(map(&src), 0x3c, 256) };
        run(&d, DIRECT, |l| {
            let w32: Write32 = call(l.as_raw(), "Write32BitValueBottomOfPipeX");
            let wait: unsafe extern "system" fn(*mut c_void, u64, u32, u32, u32, u32) = call(l.as_raw(), "Wait32BitValueX");
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) =
                call(l.as_raw(), "CopyBufferRegion");
            // SAFETY: the methods' shapes, on our buffers.
            unsafe {
                w32(l.as_raw(), gpu_address(&word), 5, 0, 0);
                wait(l.as_raw(), gpu_address(&word), D3D12_COMPARISON_FUNC_EQUAL.0 as u32, 5, 0, 0);
                copy(l.as_raw(), dst.as_raw(), 0, src.as_raw(), 0, 256);
                transition(l, &word, 0x400, 0x800);
                copy(l.as_raw(), dst.as_raw(), 0, word.as_raw(), 0, 4);
            }
        });
        // SAFETY: a mapped readback buffer.
        let out = unsafe { std::slice::from_raw_parts(map(&dst), 256) };
        assert_eq!(out[..4], 5u32.to_le_bytes());
        assert!(out[4..].iter().all(|&b| b == 0x3c));
    }

    type CopyMemory = unsafe extern "system" fn(*mut c_void, u64, u64, u64, u32);

    /// Copies and fills between title GPU addresses land, on both list classes: every fill width,
    /// and a fill longer than the pattern staged for it.
    #[test]
    fn memory_copies_and_fills_reach_title_buffers() {
        let Some(d) = title_device() else { return };
        let src = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3);
        let dst = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(0x10000), 0x400);
        // SAFETY: a mapped upload buffer.
        unsafe { std::slice::from_raw_parts_mut(map(&src), 256).iter_mut().enumerate().for_each(|(i, b)| *b = i as u8) };
        let (s, at) = (gpu_address(&src), gpu_address(&dst));
        run(&d, DIRECT, |l| {
            let copy: CopyMemory = call(l.as_raw(), "CopyMemoryToMemoryX");
            let f32: unsafe extern "system" fn(*mut c_void, u64, u64, u32, u32) = call(l.as_raw(), "FillMemoryWith32BitValueX");
            let f64: unsafe extern "system" fn(*mut c_void, u64, u64, u64, u32) = call(l.as_raw(), "FillMemoryWith64BitValueX");
            let f128: unsafe extern "system" fn(*mut c_void, u64, u64, *const [u32; 4], u32) =
                call(l.as_raw(), "FillMemoryWith128BitValueX");
            // SAFETY: the methods' shapes, into our buffers.
            unsafe {
                copy(l.as_raw(), at, s, 256, 0);
                f32(l.as_raw(), at + 0x100, 0x100, 0xaabb_ccdd, 0);
                f64(l.as_raw(), at + 0x200, 0x100, 0x1122_3344_5566_7788, 0);
                f128(l.as_raw(), at + 0x300, 0x100, &[1, 2, 3, 4], 0);
                f32(l.as_raw(), at + 0x1000, 0xa000, 0x5a5a_5a5a, 0);
            }
        });
        run(&d, DMA, |l| {
            let copy: CopyMemory = call(l.as_raw(), "CopyMemoryToMemoryX");
            let f32: unsafe extern "system" fn(*mut c_void, u64, u64, u32, u32) = call(l.as_raw(), "FillMemoryWith32BitValueX");
            // SAFETY: as above.
            unsafe {
                copy(l.as_raw(), at + 0x400, s + 0x80, 0x80, 0);
                f32(l.as_raw(), at + 0x500, 0x100, 0x0101_0101, 0);
            }
        });
        // SAFETY: a mapped readback buffer.
        let out = unsafe { std::slice::from_raw_parts(map(&dst), 0x10000) };
        let words =
            |from: usize, n: usize| out[from..from + n].chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect::<Vec<_>>();
        assert!(out[..0x100].iter().enumerate().all(|(i, &b)| b == i as u8));
        assert!(words(0x100, 0x100).iter().all(|&w| w == 0xaabb_ccdd));
        assert!(words(0x200, 0x100).chunks(2).all(|w| w == [0x5566_7788, 0x1122_3344]));
        assert!(words(0x300, 0x100).chunks(4).all(|w| w == [1, 2, 3, 4]));
        assert!(out[0x400..0x480].iter().enumerate().all(|(i, &b)| b == 0x80 + i as u8));
        assert!(out[0x500..0x600].iter().all(|&b| b == 1));
        assert!(out[0x1000..0xb000].iter().all(|&b| b == 0x5a) && out[0xb000] == 0, "the long fill, and not a byte past it");
    }

    /// A multisampled target is discarded and resolved into a plain one.
    #[test]
    fn resolve_and_discard_record_and_the_list_runs() {
        let Some(d) = title_device() else { return };
        let target = |samples| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let msaa = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(4), 0x4);
        let plain = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(1), 0x1000);
        run(&d, DIRECT, |l| {
            let discard: unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D12_DISCARD_REGION) =
                call(l.as_raw(), "DiscardResource");
            let resolve: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u32, u32) =
                call(l.as_raw(), "ResolveSubresource");
            // SAFETY: the methods' shapes, on our textures.
            unsafe {
                discard(l.as_raw(), msaa.as_raw(), std::ptr::null());
                super::resources::transition(l, &msaa, 0x4, 0x2000);
                resolve(l.as_raw(), plain.as_raw(), 0, msaa.as_raw(), 0, DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32);
            }
        });
    }

    /// A region of a multisampled target resolves into a region of a plain one, through the PC's
    /// `ResolveSubresourceRegion`; the texels around it keep their colour, and a sampler-feedback mode fails by name.
    #[test]
    fn a_resolved_region_lands_where_it_is_asked_and_nowhere_else() {
        let Some(d) = title_device() else { return };
        let target = |samples| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let msaa = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(4), 0x4);
        let plain = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(1), 0x4);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256 * 64), 0x400);
        let (_h1, msaa_rtv) = super::resources::rtv_heap(&d);
        let (_h2, plain_rtv) = super::resources::rtv_heap(&d);
        let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: CreateRenderTargetView's shape, each texture's own view.
        unsafe {
            view(d.as_raw(), msaa.as_raw(), std::ptr::null(), msaa_rtv);
            view(d.as_raw(), plain.as_raw(), std::ptr::null(), plain_rtv);
        }
        const SITE: &str = "ID3D12GraphicsCommandList::ResolveSubresourceRegion";
        let refused = crate::xs::failures::count_here(SITE, E_NOTIMPL);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                call(raw, "ClearRenderTargetView");
            type Resolve = unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                u32,
                u32,
                u32,
                *mut c_void,
                u32,
                *const windows::Win32::Foundation::RECT,
                u32,
                u32,
            );
            let resolve: Resolve = call(raw, "ResolveSubresourceRegion");
            #[repr(C)]
            struct Location {
                resource: *mut c_void,
                kind: u32,
                pad: u32,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            }
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(raw, "CopyTextureRegion");
            let area = windows::Win32::Foundation::RECT { left: 8, top: 8, right: 24, bottom: 24 };
            let format = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;
            // SAFETY: the methods' shapes, on the test's textures.
            unsafe {
                clear(raw, msaa_rtv, &[1.0, 0.0, 0.0, 1.0], 0, std::ptr::null());
                clear(raw, plain_rtv, &[0.0, 0.0, 1.0, 1.0], 0, std::ptr::null());
                transition(l, &msaa, 0x4, 0x2000);
                transition(l, &plain, 0x4, 0x1000);
                resolve(raw, plain.as_raw(), 0, 32, 40, msaa.as_raw(), 0, &area, format, D3D12_RESOLVE_MODE_AVERAGE.0 as u32);
                resolve(raw, plain.as_raw(), 0, 0, 0, msaa.as_raw(), 0, &area, format, D3D12_RESOLVE_MODE_DECODE_SAMPLER_FEEDBACK.0 as u32);
                transition(l, &plain, 0x1000, 0x800);
                let src = Location { resource: plain.as_raw(), kind: 0, pad: 0, footprint: Default::default() };
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: 64,
                        Height: 64,
                        Depth: 1,
                        RowPitch: 256,
                    },
                };
                let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
                copy(raw, &dst, 0, 0, 0, &src, std::ptr::null());
            }
        });
        assert!(crate::xs::failures::count_here(SITE, E_NOTIMPL) > refused, "a sampler-feedback mode fails by name");
        // SAFETY: a mapped readback buffer of 64 rows the GPU is done with.
        let texels = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64 * 64) };
        let (red, blue) = (0xff00_00ff_u32, 0xffff_0000_u32);
        for y in 0..64 {
            for x in 0..64 {
                let inside = (32..48).contains(&x) && (40..56).contains(&y);
                let want = if inside { red } else { blue };
                assert_eq!(texels[y * 64 + x], want, "texel ({x}, {y})");
            }
        }
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// `AtomicCopyBufferUINT` and `AtomicCopyBufferUINT64` copy one word each to where they are asked, with a
    /// dependent resource passed along.
    #[test]
    fn atomic_copies_land_one_word_each() {
        let Some(d) = title_device() else { return };
        let src = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        // SAFETY: mapped buffers of 256 bytes each.
        unsafe {
            std::slice::from_raw_parts_mut(map(&src).cast::<u32>(), 64).iter_mut().enumerate().for_each(|(k, w)| *w = 0x1000 + k as u32);
            std::ptr::write_bytes(map(&back), 0, 256);
        }
        type Atomic = unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            u64,
            *mut c_void,
            u64,
            u32,
            *const *mut c_void,
            *const D3D12_SUBRESOURCE_RANGE_UINT64,
        );
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let copy32: Atomic = call(raw, "AtomicCopyBufferUINT");
            let copy64: Atomic = call(raw, "AtomicCopyBufferUINT64");
            let deps = [src.as_raw()];
            let ranges = [D3D12_SUBRESOURCE_RANGE_UINT64 { Subresource: 0, Range: D3D12_RANGE_UINT64 { Begin: 0, End: 256 } }];
            // SAFETY: the methods' shapes, on the test's buffers.
            unsafe {
                copy32(raw, back.as_raw(), 16, src.as_raw(), 8, 0, std::ptr::null(), std::ptr::null());
                copy64(raw, back.as_raw(), 32, src.as_raw(), 24, 1, deps.as_ptr(), ranges.as_ptr());
            }
        });
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        assert_eq!(got[4], 0x1002, "the 32-bit word from byte 8 at byte 16");
        assert_eq!((got[8], got[9]), (0x1006, 0x1007), "the 64-bit word from byte 24 at byte 32");
        assert!(got.iter().enumerate().filter(|(k, _)| ![4, 8, 9].contains(k)).all(|(_, &w)| w == 0), "nothing else: {got:?}");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// The console's scheduling, binning, prefetch and hierarchical-stencil hints are answered, as nothing, and the list
    /// still records and runs.
    #[test]
    fn the_consoles_gpu_hints_record_as_nothing() {
        let Some(d) = title_device() else { return };
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            for name in [
                "SetGraphicsShaderLimitsX",
                "SetComputeShaderLimitsX",
                "SetDeferredPrimitiveBatchBinningX",
                "DeferredPrimitiveBreakBatchX",
                "PrefetchMemoryX",
                "PrefetchPipelineStateX",
                "SetHiStencilControlX",
                "SetHiStencilStateX",
                "NopX",
            ] {
                let hint: unsafe extern "system" fn(*mut c_void, u64, u64, u64) -> u64 = call(raw, name);
                // SAFETY: a method that reads none of its arguments.
                assert_eq!(unsafe { hint(raw, 0, 0, 0) }, 0, "{name}");
            }
        });
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A render pass clears its 4x target as its beginning access asks and resolves it into a plain one at its end:
    /// the plain texture reads back as the clear colour everywhere.
    #[test]
    fn a_render_pass_clears_and_resolves_its_target() {
        let Some(d) = title_device() else { return };
        let target = |samples| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let msaa = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(4), 0x4);
        let plain = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(1), 0x1000);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256 * 64), 0x400);
        let (_h, rtv) = super::resources::rtv_heap(&d);
        let view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: CreateRenderTargetView's shape.
        unsafe { view(d.as_raw(), msaa.as_raw(), std::ptr::null(), rtv) };
        let area = windows::Win32::Foundation::RECT { left: 0, top: 0, right: 64, bottom: 64 };
        let subresource = D3D12_RENDER_PASS_ENDING_ACCESS_RESOLVE_SUBRESOURCE_PARAMETERS {
            SrcSubresource: 0,
            DstSubresource: 0,
            DstX: 0,
            DstY: 0,
            SrcRect: area,
        };
        // SAFETY: the console's objects in the PC's resource fields, read by the Core as pointers and never released.
        let (src_field, dst_field) = unsafe {
            (
                std::mem::transmute::<*mut c_void, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(msaa.as_raw()),
                std::mem::transmute::<*mut c_void, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(plain.as_raw()),
            )
        };
        let desc = D3D12_RENDER_PASS_RENDER_TARGET_DESC {
            cpuDescriptor: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: rtv as usize },
            BeginningAccess: D3D12_RENDER_PASS_BEGINNING_ACCESS {
                Type: D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR,
                Anonymous: D3D12_RENDER_PASS_BEGINNING_ACCESS_0 {
                    Clear: D3D12_RENDER_PASS_BEGINNING_ACCESS_CLEAR_PARAMETERS {
                        ClearValue: D3D12_CLEAR_VALUE {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0, 1.0, 0.0, 1.0] },
                        },
                    },
                },
            },
            EndingAccess: D3D12_RENDER_PASS_ENDING_ACCESS {
                Type: D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_RESOLVE,
                Anonymous: D3D12_RENDER_PASS_ENDING_ACCESS_0 {
                    Resolve: std::mem::ManuallyDrop::new(D3D12_RENDER_PASS_ENDING_ACCESS_RESOLVE_PARAMETERS {
                        pSrcResource: src_field,
                        pDstResource: dst_field,
                        SubresourceCount: 1,
                        pSubresourceParameters: &subresource,
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        ResolveMode: D3D12_RESOLVE_MODE_AVERAGE,
                        PreserveResolveSource: false.into(),
                    }),
                },
            },
        };
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            type Begin = unsafe extern "system" fn(*mut c_void, u32, *const D3D12_RENDER_PASS_RENDER_TARGET_DESC, *const c_void, u32);
            let begin: Begin = call(raw, "BeginRenderPass");
            let end: unsafe extern "system" fn(*mut c_void) = call(raw, "EndRenderPass");
            #[repr(C)]
            struct Location {
                resource: *mut c_void,
                kind: u32,
                pad: u32,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            }
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(raw, "CopyTextureRegion");
            // SAFETY: the methods' shapes, on the test's textures.
            unsafe {
                begin(raw, 1, &desc, std::ptr::null(), 0);
                end(raw);
                transition(l, &plain, 0x1000, 0x800);
                let src = Location { resource: plain.as_raw(), kind: 0, pad: 0, footprint: Default::default() };
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: 64,
                        Height: 64,
                        Depth: 1,
                        RowPitch: 256,
                    },
                };
                let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
                copy(raw, &dst, 0, 0, 0, &src, std::ptr::null());
            }
        });
        // SAFETY: a mapped readback buffer of 64 rows the GPU is done with.
        let texels = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64 * 64) };
        let green = 0xff00_ff00_u32;
        assert!(texels.iter().all(|&t| t == green), "every texel the cleared colour; first {:#x}", texels[0]);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    fn fence_word(f: &Unknown) -> u64 {
        let get: unsafe extern "system" fn(*mut c_void) -> u64 = call(f.as_raw(), "GetGpuAddressX");
        // SAFETY: GetGpuAddressX's shape.
        let at = unsafe { get(f.as_raw()) };
        assert_ne!(at, 0);
        at
    }

    fn word_reaches(at: u64, value: u64) -> bool {
        let w = crate::xs::labels::Wait::new(at, true, D3D12_COMPARISON_FUNC_EQUAL.0 as u32, value, 0);
        w.until(Duration::from_secs(2))
    }

    /// A fence's word holds its completed value: it follows a queue's signal once the GPU gets
    /// there, and a CPU signal at once.
    #[test]
    fn a_fence_word_follows_the_fence() {
        let Some(d) = title_device() else { return };
        let (q, f) = (queue(&d, DIRECT), fence(&d));
        let at = fence_word(&f);
        // SAFETY: the fence's word, ours to read.
        assert_eq!(unsafe { (at as *const u64).read_volatile() }, 0);
        signal(&q, &f, 5);
        assert!(word_reaches(at, 5));
        let cpu: unsafe extern "system" fn(*mut c_void, u64) -> Hresult = call(f.as_raw(), "Signal");
        // SAFETY: the fence's Signal.
        assert_eq!(unsafe { cpu(f.as_raw(), 7) }, S_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { (at as *const u64).read_volatile() }, 7);
    }

    /// A list's write to a fence's word signals the fence there, and another queue's list waiting
    /// on the word runs once it does; the second form of the write lands like the first.
    #[test]
    fn a_gpu_write_to_a_fence_word_signals_the_fence() {
        let Some(d) = title_device() else { return };
        let (f, done) = (fence(&d), fence(&d));
        let at = fence_word(&f);
        let labels = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(16), 0x400);
        let (waiter, a) = (queue(&d, DIRECT), allocator(&d, DIRECT));
        let l = list(&d, DIRECT, &a);
        let wait: unsafe extern "system" fn(*mut c_void, u64, u32, u64, u32) = call(l.as_raw(), "Wait64BitValueX");
        // SAFETY: the method's shape, on the fence's word.
        unsafe { wait(l.as_raw(), at, D3D12_COMPARISON_FUNC_GREATER_EQUAL.0 as u32, 9, 0) };
        assert_eq!(close(&l), S_OK);
        execute(&waiter, &[&l]);
        signal(&waiter, &done, 1);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(completed(&done), 0, "held until the word reaches 9");
        run(&d, DIRECT, |l| {
            let w64: Write64 = call(l.as_raw(), "Write64BitValueBottomOfPipeX");
            let second: unsafe extern "system" fn(*mut c_void, u64, u64, u32, u32, u32) = call(l.as_raw(), "Write64BitValueBottomOfPipe2X");
            // SAFETY: the methods' shapes, on the fence's word and our buffer.
            unsafe {
                w64(l.as_raw(), at, 9, 0, 0);
                second(l.as_raw(), gpu_address(&labels), 0x1234_5678_9abc, 0, 0, 0);
            }
        });
        assert_eq!(completed(&f), 9);
        assert!(word_reaches(at, 9));
        wait_cpu(&done, 1);
        // SAFETY: a mapped readback buffer.
        assert_eq!(unsafe { map(&labels).cast::<u64>().read() }, 0x1234_5678_9abc);
    }

    #[test]
    fn sync_points_record_and_the_list_runs() {
        let Some(d) = title_device() else { return };
        let (src, dst) =
            (committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3), committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400));
        // SAFETY: a mapped upload buffer.
        unsafe { std::ptr::write_bytes(map(&src), 0x3c, 256) };
        run(&d, DIRECT, |l| {
            type Sync = unsafe extern "system" fn(*mut c_void, u32, u32, u64, usize);
            let (top, bottom): (Sync, Sync) = (call(l.as_raw(), "SyncTopOfPipeX"), call(l.as_raw(), "SyncBottomOfPipeX"));
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) =
                call(l.as_raw(), "CopyBufferRegion");
            // SAFETY: the methods' shapes, on our buffers.
            unsafe {
                bottom(l.as_raw(), 0, 0, 0, 0);
                copy(l.as_raw(), dst.as_raw(), 0, src.as_raw(), 0, 256);
                top(l.as_raw(), 1, 0, gpu_address(&dst), 256);
            }
        });
        // SAFETY: a mapped readback buffer.
        assert!(unsafe { std::slice::from_raw_parts(map(&dst), 256) }.iter().all(|&b| b == 0x3c));
    }

    #[test]
    fn a_command_signature_takes_its_arguments() {
        let Some(d) = title_device() else { return };
        type F = unsafe extern "system" fn(*mut c_void, *const c_void, *mut c_void, *const Guid, *mut *mut c_void) -> Hresult;
        let f: F = call(d.as_raw(), "CreateCommandSignature");
        let dispatch: [u32; 4] = [D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32, 0, 0, 0];
        let desc = crate::xs::pageables::CommandSignatureDesc { stride: 12, count: 1, arguments: &dispatch, node_mask: 0 };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateCommandSignature's shape.
        take(unsafe { f(d.as_raw(), (&raw const desc).cast(), std::ptr::null_mut(), &IID_COMMAND_SIGNATURE, &mut out) }, out);
        let bad = crate::xs::pageables::CommandSignatureDesc { arguments: std::ptr::null(), ..desc };
        // SAFETY: as above, with arguments missing.
        assert_eq!(unsafe { f(d.as_raw(), (&raw const bad).cast(), std::ptr::null_mut(), &IID_COMMAND_SIGNATURE, &mut out) }, E_INVALIDARG);
    }

    #[test]
    fn residency_is_immediate_and_fences_wake_together() {
        let Some(d) = title_device() else { return };
        let (a, b) = (fence(&d), fence(&d));
        type Enqueue = unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void, *mut c_void, u64) -> Hresult;
        let enqueue: Enqueue = call(d.as_raw(), "EnqueueMakeResident");
        // SAFETY: EnqueueMakeResident's shape, with no objects.
        assert_eq!(unsafe { enqueue(d.as_raw(), 0, 0, std::ptr::null(), a.as_raw(), 3) }, S_OK);
        assert_eq!(completed(&a), 3);
        let resident: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) -> Hresult = call(d.as_raw(), "MakeResident");
        // SAFETY: MakeResident's shape.
        assert_eq!(unsafe { resident(d.as_raw(), 0, std::ptr::null()) }, S_OK);
        // SAFETY: as above.
        unsafe { enqueue(d.as_raw(), 0, 0, std::ptr::null(), b.as_raw(), 1) };
        type Multiple = unsafe extern "system" fn(*mut c_void, *const *mut c_void, *const u64, u32, u32, *mut c_void) -> Hresult;
        let wait: Multiple = call(d.as_raw(), "SetEventOnMultipleFenceCompletion");
        let (fences, values) = ([a.as_raw(), b.as_raw()], [3u64, 1]);
        // SAFETY: the method's shape; a null event blocks until both are reached, which they are.
        match unsafe { wait(d.as_raw(), fences.as_ptr(), values.as_ptr(), 2, 0, std::ptr::null_mut()) } {
            E_NOTIMPL => skip("this host's D3D12 has no SetEventOnMultipleFenceCompletion"),
            hr => assert_eq!(hr, S_OK),
        }
    }

    #[test]
    fn the_console_reports_a_series_s_and_no_pipeline_library() {
        let Some(d) = title_device() else { return };
        let f: unsafe extern "system" fn(*mut c_void, *mut HardwareConfiguration) = call(d.as_raw(), "GetGpuHardwareConfigurationX");
        // SAFETY: plain data.
        let mut c: HardwareConfiguration = unsafe { std::mem::zeroed() };
        // SAFETY: the method's shape.
        unsafe { f(d.as_raw(), &mut c) };
        assert_eq!(c, SERIES_S);
        type Library = unsafe extern "system" fn(*mut c_void, *const c_void, usize, *const Guid, *mut *mut c_void) -> Hresult;
        let lib: Library = call(d.as_raw(), "CreatePipelineLibrary");
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: the method's shape.
        assert_eq!(unsafe { lib(d.as_raw(), std::ptr::null(), 0, &IID_RESOURCE, &mut out) }, DXGI_ERROR_UNSUPPORTED);
        assert!(out.is_null());
        let meta: unsafe extern "system" fn(*mut c_void, *mut u32, *mut c_void) -> Hresult = call(d.as_raw(), "EnumerateMetaCommands");
        let mut count = 7;
        // SAFETY: the method's shape.
        assert_eq!(unsafe { meta(d.as_raw(), &mut count, std::ptr::null_mut()) }, S_OK);
        assert_eq!(count, 0);
    }
}

/// Root signatures written and read back through the `d3d12_xs` exports, checked against the
/// host's own serializer.
mod root_signatures {
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::*;

    use super::*;
    use crate::xs::abi::{IID_ROOT_SIGNATURE_DESERIALIZER, IID_VERSIONED_ROOT_SIGNATURE_DESERIALIZER};
    use crate::xs::rootsig::{Body, Param, Range, RootSig, Sampler, V1_0, V1_1, VersionedC};
    use crate::xs::signature::{create_deserializer, create_versioned_deserializer, serialize, serialize_versioned};

    fn sample() -> RootSig {
        RootSig {
            version: V1_1,
            flags: 0x1,
            params: vec![
                Param {
                    visibility: 0,
                    body: Body::Table(vec![
                        Range { kind: 0, count: 4, base: 1, space: 0, flags: 0x4, offset: 0 },
                        Range { kind: 1, count: 2, base: 0, space: 2, flags: 0, offset: 0xffff_ffff },
                    ]),
                },
                Param { visibility: 5, body: Body::Constants { register: 3, space: 0, count: 16 } },
                Param { visibility: 0, body: Body::Descriptor { kind: crate::xs::rootsig::CBV, register: 0, space: 1, flags: 0x8 } },
            ],
            samplers: vec![Sampler { words: [0x15, 1, 1, 1, 0, 16, 2, 0, 0, 0x7f7f_ffff, 0, 0, 0], flags: 0 }],
        }
    }

    fn bytes(blob: &Unknown) -> Vec<u8> {
        let ptr: unsafe extern "system" fn(*mut c_void) -> *const u8 = call(blob.as_raw(), "GetBufferPointer");
        let len: unsafe extern "system" fn(*mut c_void) -> usize = call(blob.as_raw(), "GetBufferSize");
        // SAFETY: the blob's own bytes.
        unsafe { std::slice::from_raw_parts(ptr(blob.as_raw()), len(blob.as_raw())) }.to_vec()
    }

    fn ours(sig: &RootSig) -> Vec<u8> {
        let d = sig.described();
        let (mut blob, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: a description `d` owns and two out pointers.
        let hr = unsafe { serialize_versioned(&*d.versioned, &mut blob, &mut error) };
        assert!(error.is_null());
        bytes(&take(hr, blob))
    }

    #[test]
    fn our_serialization_is_the_hosts() {
        let sig = sample();
        let d = sig.described();
        let mut blob: Option<ID3DBlob> = None;
        // SAFETY: the description has the host's layout, which the console shares.
        unsafe { D3D12SerializeVersionedRootSignature((&raw const *d.versioned).cast(), &mut blob, None) }.unwrap();
        let blob = blob.unwrap();
        // SAFETY: the host blob's bytes.
        let host = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
        let host_part = xsemu_shader::container::Dxbc::parse(host).unwrap().part(xsemu_shader::container::FourCC::RTS0).unwrap().to_vec();
        assert_eq!(RootSig::from_rts0(&host_part), Ok(sig.clone()), "the host's bytes read as what was described");
        assert_eq!(sig.to_rts0(), host_part, "the same RTS0 bytes");
        assert_eq!(RootSig::parse(&ours(&sig)), Ok(sig));
    }

    #[test]
    fn the_deserializers_describe_what_was_serialized() {
        let sig = sample();
        let blob = ours(&sig);
        let mut out = std::ptr::null_mut();
        // SAFETY: our blob and the deserializer's IID.
        let v = take(
            unsafe {
                create_versioned_deserializer(blob.as_ptr().cast(), blob.len(), &IID_VERSIONED_ROOT_SIGNATURE_DESERIALIZER, &mut out)
            },
            out,
        );
        let unconverted: unsafe extern "system" fn(*mut c_void) -> *const VersionedC = call(v.as_raw(), "GetUnconvertedRootSignatureDesc");
        // SAFETY: the description the deserializer holds.
        let d = unsafe { *unconverted(v.as_raw()) };
        assert_eq!(d.version, V1_1);
        // SAFETY: as above.
        assert_eq!(unsafe { RootSig::from_desc(d.version, &d.desc) }, Ok(sig.clone()));
        let at: unsafe extern "system" fn(*mut c_void, u32, *mut *const VersionedC) -> Hresult =
            call(v.as_raw(), "GetRootSignatureDescAtVersion");
        let mut v10 = std::ptr::null();
        // SAFETY: the method's shape.
        assert_eq!(unsafe { at(v.as_raw(), V1_0, &mut v10) }, S_OK);
        // SAFETY: as above.
        let d10 = unsafe { *v10 };
        // SAFETY: as above.
        assert_eq!(unsafe { RootSig::from_desc(V1_0, &d10.desc) }, Ok(sig.at_version(V1_0)));
        // SAFETY: as above, with a version that doesn't exist.
        assert_eq!(unsafe { at(v.as_raw(), 9, &mut v10) }, E_INVALIDARG);

        // SAFETY: our blob and the plain deserializer's IID.
        let plain = take(unsafe { create_deserializer(blob.as_ptr().cast(), blob.len(), &IID_ROOT_SIGNATURE_DESERIALIZER, &mut out) }, out);
        let get: unsafe extern "system" fn(*mut c_void) -> *const crate::xs::rootsig::DescC = call(plain.as_raw(), "GetRootSignature");
        // SAFETY: the description the deserializer holds.
        assert_eq!(unsafe { RootSig::from_desc(V1_0, &*get(plain.as_raw())) }, Ok(sig.at_version(V1_0)));
    }

    #[test]
    fn a_bad_description_comes_back_with_an_error_blob() {
        let mut sig = sample();
        sig.version = V1_0;
        let d = sig.described();
        let (mut blob, mut error) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: a 1.0 description handed to the 1.0 entry point with a version it refuses.
        assert_eq!(unsafe { serialize(&d.versioned.desc, V1_1, &mut blob, &mut error) }, E_INVALIDARG);
        assert!(blob.is_null());
        // SAFETY: the error blob the call made.
        let text = bytes(&unsafe { Unknown::from_raw(error) }.unwrap());
        assert!(String::from_utf8_lossy(&text).contains("version 1.0"), "{text:?}");
        let mut out = std::ptr::null_mut();
        // SAFETY: bytes that aren't a root signature.
        assert_eq!(unsafe { create_deserializer(b"DXBC".as_ptr().cast(), 4, &IID_ROOT_SIGNATURE_DESERIALIZER, &mut out) }, E_INVALIDARG);
    }
}

/// The DXGI chain a title walks from its device: device → IDXGIDevice → adapter → output, and
/// back up through `GetParent`.
mod dxgi {
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_MODE_DESC, DXGI_MODE_SCALING_UNSPECIFIED,
        DXGI_MODE_SCANLINE_ORDER_PROGRESSIVE, DXGI_RATIONAL,
    };
    use windows::Win32::Graphics::Dxgi::{DXGI_ADAPTER_DESC1, DXGI_OUTPUT_DESC};

    use super::*;
    use crate::xs::abi::{
        IID_DEVICE, IID_DXGI_ADAPTER, IID_DXGI_DEVICE, IID_DXGI_DEVICE2, IID_DXGI_FACTORY1, IID_DXGI_OUTPUT, IID_IUNKNOWN,
    };
    use crate::xs::com::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND, E_NOINTERFACE};
    use crate::xs::dxgi::{ConsoleMode, HEIGHT, REFRESH_HZ, WIDTH, adapter_name};

    type Query = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult;
    type Out = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hresult;
    type Indexed = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> Hresult;

    fn query(o: &Unknown, iid: &Guid) -> (Hresult, *mut c_void) {
        let f: Query = call(o.as_raw(), "QueryInterface");
        let mut out = std::ptr::null_mut();
        // SAFETY: QueryInterface's shape.
        (unsafe { f(o.as_raw(), iid, &mut out) }, out)
    }

    #[test]
    fn a_title_walks_from_its_device_to_the_display() {
        let Some(d) = title_device() else { return };
        let (hr, raw) = query(&d, &IID_DXGI_DEVICE);
        let dxgi = take(hr, raw);
        let (hr, again) = query(&d, &IID_DXGI_DEVICE2);
        assert_eq!(again, take(hr, again).as_raw());
        assert_eq!(again, dxgi.as_raw(), "one DXGI view per device");
        let (hr, back) = query(&dxgi, &IID_DEVICE);
        assert_eq!(take(hr, back).as_raw(), d.as_raw(), "the DXGI view gives the device back");
        let (hr, a) = query(&d, &IID_IUNKNOWN);
        let (hr2, b) = query(&dxgi, &IID_IUNKNOWN);
        assert_eq!(take(hr, a).as_raw(), take(hr2, b).as_raw(), "one IUnknown identity for the device and its DXGI view");

        let get_adapter: Out = call(dxgi.as_raw(), "GetAdapter");
        let mut out = std::ptr::null_mut();
        // SAFETY: GetAdapter's shape.
        let adapter = take(unsafe { get_adapter(dxgi.as_raw(), &mut out) }, out);
        let desc: unsafe extern "system" fn(*mut c_void, *mut DXGI_ADAPTER_DESC1) -> Hresult = call(adapter.as_raw(), "GetDesc1");
        let mut a = DXGI_ADAPTER_DESC1::default();
        // SAFETY: GetDesc1's shape.
        assert_eq!(unsafe { desc(adapter.as_raw(), &mut a) }, S_OK);
        let name = String::from_utf16_lossy(&a.Description);
        assert_eq!(name.trim_end_matches('\0'), adapter_name());
        assert_eq!((a.VendorId, a.DedicatedVideoMemory, a.SharedSystemMemory as u64), (0x1002, 0, 7_998 << 20));

        let enum_outputs: Indexed = call(adapter.as_raw(), "EnumOutputs");
        // SAFETY: EnumOutputs's shape.
        let output = take(unsafe { enum_outputs(adapter.as_raw(), 0, &mut out) }, out);
        // SAFETY: as above, for an output that isn't there.
        assert_eq!(unsafe { enum_outputs(adapter.as_raw(), 1, &mut out) }, DXGI_ERROR_NOT_FOUND);
        assert!(out.is_null());
        let (hr, same) = query(&output, &IID_DXGI_OUTPUT);
        assert_eq!(take(hr, same).as_raw(), output.as_raw());

        let get_desc: unsafe extern "system" fn(*mut c_void, *mut DXGI_OUTPUT_DESC) -> Hresult = call(output.as_raw(), "GetDesc");
        let mut o = DXGI_OUTPUT_DESC::default();
        // SAFETY: GetDesc's shape.
        assert_eq!(unsafe { get_desc(output.as_raw(), &mut o) }, S_OK);
        assert_eq!((o.DesktopCoordinates.right, o.DesktopCoordinates.bottom), (WIDTH as i32, HEIGHT as i32));
        type Modes = unsafe extern "system" fn(*mut c_void, i32, u32, *mut u32, *mut DXGI_MODE_DESC) -> Hresult;
        let modes: Modes = call(output.as_raw(), "GetDisplayModeList");
        let mut count = 0;
        // SAFETY: GetDisplayModeList's shape, asking for the count.
        assert_eq!(unsafe { modes(output.as_raw(), DXGI_FORMAT_B8G8R8A8_UNORM.0, 0, &mut count, std::ptr::null_mut()) }, S_OK);
        assert_eq!(count, 1);
        let mut mode = DXGI_MODE_DESC::default();
        // SAFETY: as above, with room for one mode.
        assert_eq!(unsafe { modes(output.as_raw(), DXGI_FORMAT_B8G8R8A8_UNORM.0, 0, &mut count, &mut mode) }, S_OK);
        assert_eq!((mode.Width, mode.Height, mode.RefreshRate.Numerator, mode.Format), (WIDTH, HEIGHT, 60, DXGI_FORMAT_B8G8R8A8_UNORM));

        let parent: Query = call(output.as_raw(), "GetParent");
        // SAFETY: GetParent's shape.
        assert_eq!(take(unsafe { parent(output.as_raw(), &IID_DXGI_ADAPTER, &mut out) }, out).as_raw(), adapter.as_raw());
        let parent: Query = call(adapter.as_raw(), "GetParent");
        // SAFETY: as above.
        let factory = take(unsafe { parent(adapter.as_raw(), &IID_DXGI_FACTORY1, &mut out) }, out);
        let enum_adapters: Indexed = call(factory.as_raw(), "EnumAdapters1");
        // SAFETY: EnumAdapters1's shape.
        assert_eq!(take(unsafe { enum_adapters(factory.as_raw(), 0, &mut out) }, out).as_raw(), adapter.as_raw());
        // SAFETY: as above.
        assert_eq!(unsafe { parent(adapter.as_raw(), &IID_DEVICE, &mut out) }, E_NOINTERFACE);
    }

    #[test]
    fn the_output_answers_the_consoles_own_slots() {
        let Some(d) = title_device() else { return };
        let (hr, raw) = query(&d, &IID_DXGI_DEVICE);
        let dxgi = take(hr, raw);
        let get_adapter: Out = call(dxgi.as_raw(), "GetAdapter");
        let mut out = std::ptr::null_mut();
        // SAFETY: GetAdapter's shape.
        let adapter = take(unsafe { get_adapter(dxgi.as_raw(), &mut out) }, out);
        let enum_outputs: Indexed = call(adapter.as_raw(), "EnumOutputs");
        // SAFETY: EnumOutputs's shape.
        let output = take(unsafe { enum_outputs(adapter.as_raw(), 0, &mut out) }, out);

        type Rational = unsafe extern "system" fn(*mut c_void, *mut DXGI_RATIONAL) -> Hresult;
        let mut r = DXGI_RATIONAL::default();
        let refresh: Rational = call(output.as_raw(), "GetRefreshRate");
        // SAFETY: GetRefreshRate's shape.
        assert_eq!(unsafe { refresh(output.as_raw(), &mut r) }, S_OK);
        assert_eq!((r.Numerator, r.Denominator), (REFRESH_HZ, 1));
        let aspect: Rational = call(output.as_raw(), "GetAspectRatio");
        // SAFETY: GetAspectRatio's shape.
        assert_eq!(unsafe { aspect(output.as_raw(), &mut r) }, S_OK);
        assert_eq!((r.Numerator, r.Denominator), (16, 9));

        type ModesX = unsafe extern "system" fn(*mut c_void, i32, u32, *mut u32, *mut ConsoleMode) -> Hresult;
        let modes: ModesX = call(output.as_raw(), "GetDisplayModeListX");
        let format = DXGI_FORMAT_R10G10B10A2_UNORM;
        let mut count = 0;
        // SAFETY: GetDisplayModeListX's shape, asking for the count.
        assert_eq!(unsafe { modes(output.as_raw(), format.0, 0, &mut count, std::ptr::null_mut()) }, S_OK);
        assert_eq!(count, 1);
        let mut list = [ConsoleMode::default(); 2];
        count = 0;
        // SAFETY: as above, with no room.
        assert_eq!(unsafe { modes(output.as_raw(), format.0, 0, &mut count, list.as_mut_ptr()) }, DXGI_ERROR_MORE_DATA);
        assert_eq!((count, list[0]), (0, ConsoleMode::default()), "nothing written when nothing fits");
        count = 2;
        // SAFETY: as above, with room for two.
        assert_eq!(unsafe { modes(output.as_raw(), format.0, 0, &mut count, list.as_mut_ptr()) }, S_OK);
        assert_eq!(count, 1);
        assert_eq!(
            list[0],
            ConsoleMode {
                width: WIDTH,
                height: HEIGHT,
                refresh: DXGI_RATIONAL { Numerator: REFRESH_HZ, Denominator: 1 },
                format,
                scanline: DXGI_MODE_SCANLINE_ORDER_PROGRESSIVE,
                scaling: DXGI_MODE_SCALING_UNSPECIFIED,
                flags: 0
            }
        );
    }

    #[test]
    fn the_dxgi_device_answers_its_own_queries() {
        let Some(d) = title_device() else { return };
        let (hr, raw) = query(&d, &IID_DXGI_DEVICE);
        let dxgi = take(hr, raw);
        let set: unsafe extern "system" fn(*mut c_void, u32) -> Hresult = call(dxgi.as_raw(), "SetMaximumFrameLatency");
        let get: unsafe extern "system" fn(*mut c_void, *mut u32) -> Hresult = call(dxgi.as_raw(), "GetMaximumFrameLatency");
        let mut latency = 0;
        // SAFETY: the methods' shapes.
        unsafe {
            assert_eq!(set(dxgi.as_raw(), 2), S_OK);
            assert_eq!(get(dxgi.as_raw(), &mut latency), S_OK);
        }
        assert_eq!(latency, 2);
        // SAFETY: as above.
        unsafe { set(dxgi.as_raw(), 0) };
        let residency: unsafe extern "system" fn(*mut c_void, *const *mut c_void, *mut u32, u32) -> Hresult =
            call(dxgi.as_raw(), "QueryResourceResidency");
        let mut status = [0u32; 2];
        let objects = [std::ptr::null_mut(); 2];
        // SAFETY: the method's shape, with two entries.
        assert_eq!(unsafe { residency(dxgi.as_raw(), objects.as_ptr(), status.as_mut_ptr(), 2) }, S_OK);
        assert_eq!(status, [1, 1]);
    }
}

mod compute {
    use windows::Win32::Graphics::Direct3D12::*;
    use xsemu_shader::container::native::{ComputeIo, RootParam, RootType};
    use xsemu_shader::container::{HwStage, NativeProgram, StageIo, Wave};
    use xsemu_shader::isa::Operand::{Int, Sgpr, Vgpr};
    use xsemu_shader::testing::{Asm, container};

    use super::resources::{DIRECT, buffer, buffer_uav, committed, descriptor_heap, gpu_address, map, rtv_heap, run, target, transition};
    use super::*;
    use crate::xs::abi::{IID_PIPELINE_STATE, IID_ROOT_SIGNATURE};
    use crate::xs::com::E_NOTIMPL;
    use crate::xs::pipeline::{ComputeDesc, StreamDesc};

    /// Writes `s2 + thread` to `s[0:1] + 4 * thread`, a group of 64 in 32-lane waves; its three root constants arrive
    /// at user data 0.
    fn store_ids() -> NativeProgram {
        let mut a = Asm::new();
        a.v("v_lshlrev_b32", 1, &[Int(2), Vgpr(0)]);
        a.v("v_add_nc_u32", 2, &[Sgpr(2), Vgpr(0)]);
        a.global("global_store_dword", 0, 2, 1, Some(Sgpr(0)), 0);
        NativeProgram {
            stage: HwStage::Cs,
            wave: Wave::W32,
            vgprs: 8,
            sgprs: 8,
            lds_bytes: 0,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 3,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo { rsrc2: 3 << 1, threads: [64, 1, 1] }),
            code: a.finish(),
        }
    }

    /// Why the host can't run translated programs: they need shader model 6.6, directly indexed heaps (resource
    /// binding tier 3) and 32-lane waves.
    pub(super) fn host_lacks() -> Option<String> {
        let device = super::super::entry::tests::host_device()?;
        let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        let mut options1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        // SAFETY: each feature's own structure and size.
        let asked = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32).is_ok()
                && device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32).is_ok()
                && device
                    .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut options1).cast(), size_of_val(&options1) as u32)
                    .is_ok()
        };
        let lacks = !asked
            || sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0
            || options.ResourceBindingTier.0 < D3D12_RESOURCE_BINDING_TIER_3.0
            || !(options1.WaveLaneCountMin..=options1.WaveLaneCountMax).contains(&32);
        lacks.then(|| {
            format!(
                "shader model {:#x}, binding tier {}, wave lanes {}..={}",
                sm.HighestShaderModel.0, options.ResourceBindingTier.0, options1.WaveLaneCountMin, options1.WaveLaneCountMax
            )
        })
    }

    type CreateX = unsafe extern "system" fn(*mut c_void, *const ComputeDesc, u32, *const c_void, *const Guid, *mut *mut c_void) -> Hresult;
    type Create = unsafe extern "system" fn(*mut c_void, *const ComputeDesc, *const Guid, *mut *mut c_void) -> Hresult;
    type FromStream = unsafe extern "system" fn(*mut c_void, *const StreamDesc, *const Guid, *mut *mut c_void) -> Hresult;

    fn desc(root: &Unknown, cs: &[u8]) -> ComputeDesc {
        ComputeDesc {
            root_signature: root.as_raw(),
            cs: cs.as_ptr().cast(),
            cs_bytes: cs.len(),
            node_mask: 0,
            cached: std::ptr::null(),
            cached_bytes: 0,
            flags: 0,
        }
    }

    /// A stream of a root signature and a compute shader, as the PC's stream helpers lay it out.
    fn stream(root: &Unknown, cs: &[u8]) -> Vec<u64> {
        vec![0, root.as_raw() as u64, 6, cs.as_ptr() as u64, cs.len() as u64]
    }

    pub(super) fn signature(d: &Unknown) -> Unknown {
        let create: unsafe extern "system" fn(*mut c_void, u32, *const u8, usize, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateRootSignature");
        let blob = b"DXBC compute";
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateRootSignature's shape; the blob is kept, not parsed.
        take(unsafe { create(d.as_raw(), 0, blob.as_ptr(), blob.len(), &IID_ROOT_SIGNATURE, &mut out) }, out)
    }

    /// What the Core can't build is refused with the method's result and nothing handed out, on any host.
    #[test]
    fn pipelines_the_core_cant_build_are_refused() {
        let Some(d) = title_device() else { return };
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let dxil_only =
            xsemu_shader::container::program::build::part(5, (6, 6), &xsemu_shader::container::program::build::bitcode(4096), &[]);
        let dxil_only = xsemu_shader::container::build::dxbc(&[(b"DXIL", &dxil_only)]);
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        assert_eq!(unsafe { create(d.as_raw(), &desc(&root, &dxil_only), &IID_PIPELINE_STATE, &mut out) }, E_NOTIMPL);
        assert!(out.is_null());
        // SAFETY: as above.
        assert_eq!(unsafe { create(d.as_raw(), &desc(&root, b"junk"), &IID_PIPELINE_STATE, &mut out) }, E_INVALIDARG);
        assert!(out.is_null());

        let cs = container(&store_ids());
        let mut graphics = stream(&root, &cs);
        graphics.extend([1, cs.as_ptr() as u64, cs.len() as u64]);
        let s = StreamDesc { bytes: graphics.len() * 8, stream: graphics.as_ptr().cast() };
        let from_stream: FromStream = call(d.as_raw(), "CreatePipelineState");
        // SAFETY: the method's shape.
        assert_eq!(unsafe { from_stream(d.as_raw(), &s, &IID_PIPELINE_STATE, &mut out) }, E_NOTIMPL, "a graphics stream");
        assert!(out.is_null());

        let create_graphics: unsafe extern "system" fn(*mut c_void, *const u8, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateGraphicsPipelineState");
        let mut described = vec![0u8; crate::xs::graphics::DESC_BYTES];
        let mut vertex = |container: &[u8]| {
            described[8..16].copy_from_slice(&(container.as_ptr() as u64).to_le_bytes());
            described[16..24].copy_from_slice(&(container.len() as u64).to_le_bytes());
            // SAFETY: the method's shape, with a description of only a vertex shader.
            unsafe { create_graphics(d.as_raw(), described.as_ptr(), &IID_PIPELINE_STATE, &mut out) }
        };
        assert_eq!(vertex(&dxil_only), E_NOTIMPL, "a vertex shader the Core can't take");
        assert_eq!(vertex(&cs), E_INVALIDARG, "a vertex shader whose container holds no vertex program");
        assert!(out.is_null());
        let vertex_only = [1u64, cs.as_ptr() as u64, cs.len() as u64];
        let s = StreamDesc { bytes: 24, stream: vertex_only.as_ptr().cast() };
        // SAFETY: the method's shape.
        assert_eq!(unsafe { from_stream(d.as_raw(), &s, &IID_PIPELINE_STATE, &mut out) }, E_INVALIDARG, "a graphics stream");
        assert!(out.is_null());
    }

    /// A serialized compute pipeline (`DeserializeComputePipelineStateX`) is made from its registers, metadata and code,
    /// and dispatches; one whose blocks are missing is refused with nothing handed out.
    #[test]
    fn a_serialized_compute_pipeline_is_made_and_dispatched() {
        use crate::xs::serialized::{Block, ComputeDesc as Serialized};
        let Some(d) = title_device() else { return };
        let f: unsafe extern "system" fn(*mut c_void, *const Serialized, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "DeserializeComputePipelineStateX");
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: the method's shape, with a description of zeros.
        assert_eq!(unsafe { f(d.as_raw(), &Serialized::default(), &IID_PIPELINE_STATE, &mut out) }, E_INVALIDARG);
        assert!(out.is_null());
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let root = signature(&d);
        let registers = [0u32, 0, 0, 64 | 1 << 16, 1, 0x402C_0041, 0];
        let metadata = [0x403u32, 0, 0, 0, 0, 0x440, 0x43, 0, 0, 0, 0, 0, 0, 0];
        let code = [0xBF81_0000u32];
        let block = |words: &[u32]| Block { at: words.as_ptr() as u64, bytes: size_of_val(words) as u64 };
        let desc = Serialized {
            root_signature: root.as_raw() as u64,
            registers: block(&registers),
            pipeline: Block::default(),
            code: block(&code),
            metadata: block(&metadata),
        };
        // SAFETY: the method's shape, with the blocks alive for the call.
        let pipeline = take(unsafe { f(d.as_raw(), &desc, &IID_PIPELINE_STATE, &mut out) }, out);
        super::resources::run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
            // SAFETY: the methods' shapes, with the test's objects.
            unsafe {
                set_signature(raw, root.as_raw());
                set_pipeline(raw, pipeline.as_raw());
                dispatch(raw, 2, 1, 1);
            }
        });
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A serialized graphics pipeline is made from its blocks, for triangles and for the console's rectangles and quads
    /// (through the host geometry shaders), and draws with each: a rectangle draw reaches the host as a triangle list
    /// and a quad draw as a line list with adjacency, whatever topology the title set. One with no blocks is refused
    /// with no object.
    #[test]
    fn a_serialized_graphics_pipeline_is_made() {
        use crate::xs::serialized::tests::{PS_CODE, STAGE_METADATA, VS_CODE, graphics_registers, pipeline_words};
        use crate::xs::serialized::{Block, GraphicsDesc, StageBlocks};
        let Some(d) = title_device() else { return };
        let f: unsafe extern "system" fn(*mut c_void, *const GraphicsDesc, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "DeserializeGraphicsPipelineStateX");
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: the method's shape, with a description of zeros.
        assert_eq!(unsafe { f(d.as_raw(), &GraphicsDesc::default(), &IID_PIPELINE_STATE, &mut out) }, E_INVALIDARG);
        assert!(out.is_null());
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let root = signature(&d);
        let (registers, triangles, rectangles, quads) =
            (graphics_registers(), pipeline_words(3), pipeline_words(0x13), pipeline_words(0x20));
        let block = |bytes: &[u8]| Block { at: bytes.as_ptr() as u64, bytes: bytes.len() as u64 };
        let words = |words: &[u32]| Block { at: words.as_ptr() as u64, bytes: size_of_val(words) as u64 };
        let desc = |pipeline: &[u8]| GraphicsDesc {
            root_signature: root.as_raw() as u64,
            registers: block(&registers),
            pipeline: block(pipeline),
            pixel: StageBlocks { code: words(&PS_CODE), metadata: words(&STAGE_METADATA) },
            vertex: StageBlocks { code: words(&VS_CODE), metadata: words(&STAGE_METADATA) },
            ..GraphicsDesc::default()
        };
        // SAFETY (both): the method's shape, with the blocks alive for the call.
        let pipeline = take(unsafe { f(d.as_raw(), &desc(&triangles), &IID_PIPELINE_STATE, &mut out) }, out);
        assert!(!pipeline.as_raw().is_null());
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: as above.
        let rect = take(unsafe { f(d.as_raw(), &desc(&rectangles), &IID_PIPELINE_STATE, &mut out) }, out);
        assert!(!rect.as_raw().is_null(), "rectangles through the geometry shader");
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: as above.
        let quad = take(unsafe { f(d.as_raw(), &desc(&quads), &IID_PIPELINE_STATE, &mut out) }, out);
        assert!(!quad.as_raw().is_null(), "quads through the geometry shader");
        let derive: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const u32, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDerivedGraphicsPipelineStateX");
        let additive = crate::xs::graphics::TargetBlend {
            enable: 1,
            src: 5,
            dst: 2,
            op: 1,
            src_alpha: 1,
            dst_alpha: 2,
            op_alpha: 1,
            logic_op: 4,
            write_mask: 0xF,
            ..Default::default()
        };
        let blend = crate::xs::graphics::Blend { targets: [additive; 8], ..Default::default() };
        let mut record = vec![2u32];
        // SAFETY: a plain struct's bytes.
        let bytes = unsafe { std::slice::from_raw_parts((&raw const blend).cast::<u32>(), size_of_val(&blend) / 4) };
        record.extend_from_slice(bytes);
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: the method's shape: a base pipeline, one change record (kind 2, a blend description).
        let derived = take(unsafe { derive(d.as_raw(), pipeline.as_raw(), 1, record.as_ptr(), &IID_PIPELINE_STATE, &mut out) }, out);
        assert!(!derived.as_raw().is_null(), "the base's programs with additive blending");
        let mut two = record.clone();
        two.extend_from_slice(&[3, 0xF]);
        two.resize(2 * record.len(), 0);
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: as above, with two change records in a row.
        let masked = take(unsafe { derive(d.as_raw(), pipeline.as_raw(), 2, two.as_ptr(), &IID_PIPELINE_STATE, &mut out) }, out);
        assert!(!masked.as_raw().is_null(), "additive blending and a sample mask, two records");
        record[0] = 8;
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: as above.
        assert_eq!(unsafe { derive(d.as_raw(), pipeline.as_raw(), 1, record.as_ptr(), &IID_PIPELINE_STATE, &mut out) }, E_NOTIMPL);
        assert!(out.is_null(), "a change of a kind the Core doesn't know");
        let rt = super::resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &super::resources::target(16), 0x4);
        let (_rtvs, rtv) = super::resources::rtv_heap(&d);
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: the method's shape.
        unsafe { make_rtv(d.as_raw(), rt.as_raw(), std::ptr::null(), rtv) };
        super::resources::run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let targets: unsafe extern "system" fn(*mut c_void, u32, *const u64, i32, *const u64) = call(raw, "OMSetRenderTargets");
            let viewports: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_VIEWPORT) = call(raw, "RSSetViewports");
            let topology: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "IASetPrimitiveTopology");
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetGraphicsRootSignature");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let draw: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32) = call(raw, "DrawInstanced");
            // SAFETY: the methods' shapes, with the test's objects. The topology is one the host doesn't have, as a
            // title's rectangle list is: it must never reach the host.
            unsafe {
                targets(raw, 1, &rtv, 0, std::ptr::null());
                viewports(raw, 1, &D3D12_VIEWPORT { Width: 16.0, Height: 16.0, MaxDepth: 1.0, ..Default::default() });
                topology(raw, 0x13);
                set_signature(raw, root.as_raw());
                set_pipeline(raw, rect.as_raw());
                draw(raw, 3, 1, 0, 0);
                draw(raw, 6, 1, 0, 0);
                topology(raw, 0x20);
                set_pipeline(raw, quad.as_raw());
                draw(raw, 4, 1, 0, 0);
                draw(raw, 8, 2, 0, 0);
                topology(raw, 4);
                set_pipeline(raw, pipeline.as_raw());
                draw(raw, 3, 1, 0, 0);
                set_pipeline(raw, derived.as_raw());
                draw(raw, 3, 1, 0, 0);
            }
        });
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A title's compute container becomes a pipeline through each creation method; set on a list (at its creation,
    /// and with `SetPipelineState`) and dispatched (`Dispatch`, and `DispatchX` counting threads), it writes title
    /// memory through the binding contract, with its root constants from the list's root arguments.
    #[test]
    fn a_translated_pipeline_dispatches_and_writes_title_memory() {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let root = signature(&d);
        let cs = container(&store_ids());
        let (create, create_x, from_stream): (Create, CreateX, FromStream) = (
            call(d.as_raw(), "CreateComputePipelineState"),
            call(d.as_raw(), "CreateComputePipelineStateX"),
            call(d.as_raw(), "CreatePipelineState"),
        );
        let words = stream(&root, &cs);
        let s = StreamDesc { bytes: words.len() * 8, stream: words.as_ptr().cast() };
        let (mut a, mut b, mut c) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: the methods' shapes.
        let (first, second, third) = unsafe {
            (
                take(create_x(d.as_raw(), &desc(&root, &cs), 0, std::ptr::null(), &IID_PIPELINE_STATE, &mut a), a),
                take(from_stream(d.as_raw(), &s, &IID_PIPELINE_STATE, &mut b), b),
                take(create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut c), c),
            )
        };

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(1024), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(1024), 0x400);
        let at = gpu_address(&memory);
        let (q, alloc, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let make: unsafe extern "system" fn(
            *mut c_void,
            *const [u32; 4],
            *mut c_void,
            *mut c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreateCommandListX");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateCommandListX's shape, starting with the first pipeline.
        let l = take(
            unsafe {
                make(d.as_raw(), &[DIRECT, 0, 0, 0], alloc.as_raw(), first.as_raw(), &crate::xs::abi::IID_GRAPHICS_COMMAND_LIST, &mut out)
            },
            out,
        );
        let raw = l.as_raw();
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
        let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) = call(raw, "SetComputeRoot32BitConstants");
        let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
        let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
        let dispatch_x: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32) = call(raw, "DispatchX");
        let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            set_signature(raw, root.as_raw());
            set_constants(raw, 0, 3, [at as u32, (at >> 32) as u32, 100].as_ptr(), 0);
            dispatch(raw, 1, 1, 1);
            set_pipeline(raw, second.as_raw());
            set_constants(raw, 0, 3, [(at + 256) as u32, ((at + 256) >> 32) as u32, 1000].as_ptr(), 0);
            dispatch_x(raw, 64, 1, 1, 0x20);
            set_pipeline(raw, third.as_raw());
            set_constants(raw, 0, 3, [(at + 512) as u32, ((at + 512) >> 32) as u32, 5000].as_ptr(), 0);
            dispatch_x(raw, 1, 1, 1, 0);
            barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
            copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 1024);
        }
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer of 1024 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 256) };
        let want: Vec<u32> = [100u32, 1000, 5000].into_iter().flat_map(|base| (0..64).map(move |i| base + i)).chain([0; 64]).collect();
        assert_eq!(got, &want[..]);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// `ExecuteIndirect` of a dispatch signature runs the translated pipeline set with its root constants, the
    /// group counts read from a title buffer by the GPU.
    #[test]
    fn an_indirect_dispatch_reads_its_group_counts_from_title_memory() {
        indirect_dispatch_reads_its_group_counts(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32);
    }

    /// The console's own dispatch argument type runs as a dispatch.
    #[test]
    fn the_consoles_dispatch_argument_type_dispatches() {
        indirect_dispatch_reads_its_group_counts(crate::xs::pageables::CONSOLE_DISPATCH);
    }

    fn indirect_dispatch_reads_its_group_counts(argument_type: u32) {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let root = signature(&d);
        let cs = container(&store_ids());
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);
        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(256), 0x8);
        let at = gpu_address(&memory);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        let arguments = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3);
        // SAFETY: a mapped upload buffer of 256 bytes: one group, at offset 16.
        unsafe { std::ptr::copy_nonoverlapping([1u32, 1, 1].as_ptr(), map(&arguments).add(16).cast(), 3) };
        let dispatches = super::graphics::command_signature(&d, &[[argument_type, 0, 0, 0]], 12);
        super::resources::run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
            let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                call(raw, "SetComputeRoot32BitConstants");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let indirect: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64) =
                call(raw, "ExecuteIndirect");
            let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
            // SAFETY: the methods' shapes, with the test's objects.
            unsafe {
                set_signature(raw, root.as_raw());
                set_pipeline(raw, pipeline.as_raw());
                set_constants(raw, 0, 3, [at as u32, (at >> 32) as u32, 300].as_ptr(), 0);
                indirect(raw, dispatches.as_raw(), 1, arguments.as_raw(), 16, std::ptr::null_mut(), 0);
                barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
                copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 256);
            }
        });
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        assert_eq!(got, &(300..364).collect::<Vec<u32>>()[..]);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// The indirect guard runs a record of all ones and one of more groups than a record may run empty, logging both
    /// when the title resets the allocator, and the record between them as the title asked.
    #[test]
    fn the_indirect_guard_runs_runaway_records_empty_and_logs_them() {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let root = signature(&d);
        let cs = container(&store_ids());
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);
        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(256), 0x8);
        let at = gpu_address(&memory);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        let arguments = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3);
        let records: [u32; 12] = [u32::MAX, u32::MAX, u32::MAX, 0, 1, 1, 1, 0, 65535, 65535, 1, 0];
        // SAFETY: a mapped upload buffer of 256 bytes: three records 16 bytes apart at offset 16.
        unsafe { std::ptr::copy_nonoverlapping(records.as_ptr(), map(&arguments).add(16).cast(), 12) };
        let dispatches = super::graphics::command_signature(&d, &[[D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32, 0, 0, 0]], 16);
        let before = crate::xs::clamp::counts();
        let (q, a, f) = (super::queue(&d, DIRECT), super::allocator(&d, DIRECT), super::fence(&d));
        let l = super::list(&d, DIRECT, &a);
        let raw = l.as_raw();
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
        let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) = call(raw, "SetComputeRoot32BitConstants");
        let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
        let indirect: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64) =
            call(raw, "ExecuteIndirect");
        let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            set_signature(raw, root.as_raw());
            set_pipeline(raw, pipeline.as_raw());
            set_constants(raw, 0, 3, [at as u32, (at >> 32) as u32, 300].as_ptr(), 0);
            indirect(raw, dispatches.as_raw(), 3, arguments.as_raw(), 16, std::ptr::null_mut(), 0);
            barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
            copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 256);
        }
        assert_eq!(close(&l), S_OK);
        super::execute(&q, &[&l]);
        super::signal(&q, &f, 1);
        super::wait_cpu(&f, 1);
        let reset: unsafe extern "system" fn(*mut c_void) -> i32 = call(a.as_raw(), "Reset");
        // SAFETY: the method's shape; the GPU is done with the allocator's list.
        assert_eq!(unsafe { reset(a.as_raw()) }, S_OK);
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        assert_eq!(got, &(300..364).collect::<Vec<u32>>()[..]);
        let made = crate::xs::entry::device().unwrap().inner.clamp.get().map(|p| p.as_ref().map(|_| ()).map_err(Clone::clone));
        assert_eq!(made, Some(Ok(())), "the guard's pass");
        let after = crate::xs::clamp::counts();
        assert!(after[0] > before[0] && after[2] > before[2], "logged {before:?} before, {after:?} after");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A list's first guarded indirect dispatch skipped by the title's predicate still opens the list's budget, so the
    /// next one, with predication off, runs as the title asked.
    #[test]
    fn a_predicated_first_indirect_dispatch_leaves_the_lists_budget_open() {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let root = signature(&d);
        let cs = container(&store_ids());
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);
        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(512), 0x8);
        let at = gpu_address(&memory);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(512), 0x400);
        let arguments = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3);
        let predicate = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(16), 0xAC3);
        // SAFETY: mapped upload buffers: one group at offset 16, and a zero predicate value.
        unsafe {
            std::ptr::copy_nonoverlapping([1u32, 1, 1].as_ptr(), map(&arguments).add(16).cast(), 3);
            std::ptr::write_bytes(map(&predicate), 0, 16);
        }
        let dispatches = super::graphics::command_signature(&d, &[[D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32, 0, 0, 0]], 12);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
            let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                call(raw, "SetComputeRoot32BitConstants");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let indirect: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64) =
                call(raw, "ExecuteIndirect");
            let set_predication: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, i32) = call(raw, "SetPredication");
            let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
            let equal_zero = D3D12_PREDICATION_OP_EQUAL_ZERO.0;
            // SAFETY: the methods' shapes, with the test's objects.
            unsafe {
                set_signature(raw, root.as_raw());
                set_pipeline(raw, pipeline.as_raw());
                set_predication(raw, predicate.as_raw(), 0, equal_zero);
                set_constants(raw, 0, 3, [at as u32, (at >> 32) as u32, 100].as_ptr(), 0);
                indirect(raw, dispatches.as_raw(), 1, arguments.as_raw(), 16, std::ptr::null_mut(), 0);
                set_predication(raw, std::ptr::null_mut(), 0, equal_zero);
                set_constants(raw, 0, 3, [(at + 256) as u32, ((at + 256) >> 32) as u32, 300].as_ptr(), 0);
                indirect(raw, dispatches.as_raw(), 1, arguments.as_raw(), 16, std::ptr::null_mut(), 0);
                barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
                copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 512);
            }
        });
        // SAFETY: a mapped readback buffer of 512 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 128) };
        assert_eq!(&got[..64], &[0; 64][..], "the predicated dispatch is skipped");
        assert_eq!(&got[64..], &(300..364).collect::<Vec<u32>>()[..], "the next one runs as asked");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A guarded indirect dispatch the title's predicate skips still has its records copied into their room, so its
    /// pass reads them and not what an earlier list left there: a later dispatch in the list keeps its budget.
    #[test]
    fn a_predicated_indirect_dispatch_is_charged_its_own_records() {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let root = signature(&d);
        let cs = container(&store_ids());
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);
        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(512), 0x8);
        let at = gpu_address(&memory);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(512), 0x400);
        let (large, empty, one) = (
            committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3),
            committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3),
            committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3),
        );
        let predicate = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(16), 0xAC3);
        // SAFETY: mapped upload buffers: three records of 2^20 groups, three empty ones, one group, a zero predicate.
        unsafe {
            std::ptr::copy_nonoverlapping([1024u32, 1024, 1, 1024, 1024, 1, 1024, 1024, 1].as_ptr(), map(&large).cast(), 9);
            std::ptr::write_bytes(map(&empty), 0, 256);
            std::ptr::copy_nonoverlapping([1u32, 1, 1].as_ptr(), map(&one).cast(), 3);
            std::ptr::write_bytes(map(&predicate), 0, 16);
        }
        let dispatches = super::graphics::command_signature(&d, &[[D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH.0 as u32, 0, 0, 0]], 12);
        let (q, a, f) = (super::queue(&d, DIRECT), super::allocator(&d, DIRECT), super::fence(&d));
        let record = |l: &Unknown, steps: &[(Option<&Unknown>, &Unknown, u32, u64, u32)], read: bool| {
            let raw = l.as_raw();
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
            let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                call(raw, "SetComputeRoot32BitConstants");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let indirect: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64) =
                call(raw, "ExecuteIndirect");
            let set_predication: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, i32) = call(raw, "SetPredication");
            let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
            let equal_zero = D3D12_PREDICATION_OP_EQUAL_ZERO.0;
            // SAFETY: the methods' shapes, with the test's objects.
            unsafe {
                set_signature(raw, root.as_raw());
                set_pipeline(raw, pipeline.as_raw());
                for &(predicated, arguments, max, to, base) in steps {
                    set_predication(raw, predicated.map_or(std::ptr::null_mut(), |p| p.as_raw()), 0, equal_zero);
                    set_constants(raw, 0, 3, [(at + to) as u32, ((at + to) >> 32) as u32, base].as_ptr(), 0);
                    indirect(raw, dispatches.as_raw(), max, arguments.as_raw(), 0, std::ptr::null_mut(), 0);
                }
                set_predication(raw, std::ptr::null_mut(), 0, equal_zero);
                if read {
                    barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
                    copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 512);
                }
            }
        };
        let reset: unsafe extern "system" fn(*mut c_void) -> i32 = call(a.as_raw(), "Reset");
        let first = super::list(&d, DIRECT, &a);
        record(&first, &[(Some(&predicate), &large, 3, 0, 100)], false);
        assert_eq!(close(&first), S_OK);
        super::execute(&q, &[&first]);
        super::signal(&q, &f, 1);
        super::wait_cpu(&f, 1);
        // SAFETY: the method's shape; the GPU is done with the allocator's list.
        assert_eq!(unsafe { reset(a.as_raw()) }, S_OK);
        let second = super::list(&d, DIRECT, &a);
        record(&second, &[(Some(&predicate), &empty, 3, 0, 100), (None, &one, 1, 256, 300)], true);
        assert_eq!(close(&second), S_OK);
        super::execute(&q, &[&second]);
        super::signal(&q, &f, 2);
        super::wait_cpu(&f, 2);
        // SAFETY: a mapped readback buffer of 512 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 128) };
        assert_eq!(&got[..64], &[0; 64][..], "the predicated dispatches are skipped");
        assert_eq!(&got[64..], &(300..364).collect::<Vec<u32>>()[..], "the last one runs as asked");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// An indirect mesh dispatch's group counts are copied into a gather buffer and flattened there into the one row of
    /// groups `DispatchMesh` issues, and into nothing past the row the host takes; the bytes between commands stay.
    #[test]
    fn an_indirect_mesh_dispatchs_group_counts_become_one_row() {
        let Some(d) = title_device() else { return };
        let arguments = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3);
        let counts: [[u32; 4]; 5] = [[3, 4, 5, 9], [65535, 1, 1, 9], [65536, 1, 1, 9], [300, 300, 1, 9], [0, 7, 7, 9]];
        // SAFETY: a mapped upload buffer of 256 bytes: five commands 16 bytes apart at offset 32.
        unsafe { std::ptr::copy_nonoverlapping(counts.as_ptr().cast::<u32>(), map(&arguments).add(32).cast(), 20) };
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        let back_host = host_resource(&back);
        run(&d, DIRECT, |l| {
            // SAFETY: a live list of ours.
            let rec = unsafe { crate::xs::list::recorder(l.as_raw()) }.unwrap();
            let source = crate::xs::draw::Source::mesh(rec, arguments.as_raw(), 32, 5, 16).unwrap();
            rec.record_holding([], |hl| {
                let (b, at) = source.record(hl);
                // SAFETY: a recording host list and live buffers.
                unsafe {
                    hl.ResourceBarrier(&[crate::d3d::transition(
                        &b,
                        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    hl.CopyBufferRegion(&back_host, 0, &b, at, 76);
                }
            });
        });
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 19) };
        assert_eq!(got, [60, 1, 1, 9, 65535, 1, 1, 9, 0, 1, 1, 9, 0, 1, 1, 9, 0, 1, 1]);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A program reading the constant placed after its own code, as consoles' compilers place them: `s_getpc_b64`, an
    /// offset added, `s_load_dword`, through the pipeline's copy of its code that `b0` names.
    #[test]
    fn a_translated_pipeline_reads_the_constants_after_its_code() {
        use xsemu_shader::isa::Fields;
        use xsemu_shader::isa::Operand::{Literal, Null};
        use xsemu_shader::testing::op;
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let assemble = |to_data: u32| {
            let mut a = Asm::new();
            a.sop1("s_getpc_b64", Sgpr(4), Null);
            a.sop2("s_add_u32", Sgpr(4), Sgpr(4), Literal(to_data));
            a.sop2("s_addc_u32", Sgpr(5), Sgpr(5), Int(0));
            a.smem("s_load_dword", 6, 4, 0, None);
            a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
            a.v("v_lshlrev_b32", 1, &[Int(2), Vgpr(0)]);
            a.v("v_mov_b32", 2, &[Sgpr(6)]);
            a.global("global_store_dword", 0, 2, 1, Some(Sgpr(0)), 0);
            a.finish()
        };
        let len = assemble(0).len() as u32;
        let mut code = assemble(4 * len - 4);
        code.push(0xC0DE_1234);
        let cs = container(&NativeProgram { code, ..store_ids() });
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(256), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        let at = gpu_address(&memory);
        let (q, alloc, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let l = list(&d, DIRECT, &alloc);
        let raw = l.as_raw();
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
        let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) = call(raw, "SetComputeRoot32BitConstants");
        let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
        let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
        let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            set_pipeline(raw, pipeline.as_raw());
            set_signature(raw, root.as_raw());
            set_constants(raw, 0, 3, [at as u32, (at >> 32) as u32, 0].as_ptr(), 0);
            dispatch(raw, 1, 1, 1);
            barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
            copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 256);
        }
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        assert!(got.iter().all(|&w| w == 0xC0DE_1234), "{got:x?}");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A compute program whose root layout starts past the stage's 16 user SGPRs, as the console's driver lays out a large
    /// root signature: its root constants are spilled to a table in the list's allocator, whose address arrives in SGPRs
    /// 0 and 1, and the program loads them from there.
    #[test]
    fn a_translated_pipeline_reads_its_spilled_root_constants() {
        use xsemu_shader::isa::Fields;
        use xsemu_shader::testing::op;
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        crate::xs::binder::set_spill(true);
        let mut a = Asm::new();
        a.smem("s_load_dwordx2", 4, 0, 0, None);
        a.smem("s_load_dword", 6, 0, 8, None);
        a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
        a.v("v_lshlrev_b32", 1, &[Int(2), Vgpr(0)]);
        a.v("v_add_nc_u32", 2, &[Sgpr(6), Vgpr(0)]);
        a.global("global_store_dword", 0, 2, 1, Some(Sgpr(4)), 0);
        let mut program = store_ids();
        program.layout[0].user_data = 16;
        program.io = StageIo::Cs(ComputeIo { rsrc2: 2 << 1, threads: [64, 1, 1] });
        program.code = a.finish();
        let cs = container(&program);
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(512), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(512), 0x400);
        let at = gpu_address(&memory);
        let (q, alloc, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let l = list(&d, DIRECT, &alloc);
        let raw = l.as_raw();
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
        let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) = call(raw, "SetComputeRoot32BitConstants");
        let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
        let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
        let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            set_pipeline(raw, pipeline.as_raw());
            set_signature(raw, root.as_raw());
            set_constants(raw, 0, 3, [at as u32, (at >> 32) as u32, 100].as_ptr(), 0);
            dispatch(raw, 1, 1, 1);
            set_constants(raw, 0, 3, [(at + 256) as u32, ((at + 256) >> 32) as u32, 7000].as_ptr(), 0);
            dispatch(raw, 1, 1, 1);
            barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
            copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 512);
        }
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer of 512 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 128) };
        let want: Vec<u32> = [100u32, 7000].into_iter().flat_map(|base| (0..64).map(move |i| base + i)).collect();
        assert_eq!(got, &want[..], "each dispatch reads the constants it was recorded with");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A compute program laid out as titles' large root signatures lay it out: 4 user SGPRs, 19 root constants from
    /// dword 16 and root UAVs at the odd dwords 35 and 37, all spilled. It loads dwords 35 to 38 with one
    /// `s_load_dwordx4` across a 16-byte boundary of the table, builds a raw V# on the second UAV's address and stores
    /// at a constant offset plus 256 bytes a group, its group's id in SGPR 4 after the user SGPRs, over three groups.
    #[test]
    fn a_spilled_layout_reaches_odd_root_descriptors_and_the_group_id() {
        use xsemu_shader::isa::Fields;
        use xsemu_shader::isa::Operand::{Literal, Null};
        use xsemu_shader::testing::op;
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        crate::xs::binder::set_spill(true);
        let mut a = Asm::new();
        a.sop2("s_and_b32", Sgpr(3), Sgpr(1), Literal(0xff));
        a.sop1("s_mov_b32", Sgpr(2), Sgpr(0));
        a.smem("s_load_dwordx4", 8, 2, 0x4c, None);
        a.smem("s_load_dwordx4", 12, 2, 0, None);
        a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
        a.sop2("s_or_b32", Sgpr(17), Sgpr(11), Literal(0x10000));
        a.sop1("s_mov_b32", Sgpr(16), Sgpr(10));
        a.sop1("s_mov_b32", Sgpr(18), Int(-1));
        a.sop1("s_mov_b32", Sgpr(19), Literal(0x1101_4fac));
        a.sop2("s_lshl_b32", Sgpr(0), Sgpr(4), Int(8));
        a.sop2("s_add_i32", Sgpr(12), Sgpr(12), Sgpr(0));
        a.sop2("s_mul_i32", Sgpr(1), Sgpr(4), Literal(1000));
        a.v("v_lshlrev_b32", 1, &[Int(2), Vgpr(0)]);
        a.v("v_add_nc_u32", 1, &[Sgpr(12), Vgpr(1)]);
        a.v("v_add_nc_u32", 2, &[Sgpr(13), Vgpr(0)]);
        a.v("v_add_nc_u32", 2, &[Sgpr(1), Vgpr(2)]);
        a.v("v_add_nc_u32", 2, &[Sgpr(8), Vgpr(2)]);
        a.buffer("buffer_store_dword", 2, 1, 16, Null, 0, false, true);
        let mut program = store_ids();
        program.layout = vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 19, base_register: 0, user_data: 16, slot: 0 },
            RootParam { root: RootType::Descriptor, table_offset_dwords: 0, sgprs: 2, base_register: 0, user_data: 35, slot: 1 },
            RootParam { root: RootType::Descriptor, table_offset_dwords: 0, sgprs: 2, base_register: 1, user_data: 37, slot: 2 },
        ];
        program.sgprs = 24;
        program.io = StageIo::Cs(ComputeIo { rsrc2: (4 << 1) | (1 << 7), threads: [64, 1, 1] });
        program.code = a.finish();
        let cs = container(&program);
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(1024), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(1024), 0x400);
        let at = gpu_address(&memory);
        let (q, alloc, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let l = list(&d, DIRECT, &alloc);
        let raw = l.as_raw();
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
        let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) = call(raw, "SetComputeRoot32BitConstants");
        let set_uav: unsafe extern "system" fn(*mut c_void, u32, u64) = call(raw, "SetComputeRootUnorderedAccessView");
        let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
        let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
        let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
        let mut constants = [0u32; 19];
        constants[0] = 64;
        constants[1] = 0x0B00_0000;
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            set_pipeline(raw, pipeline.as_raw());
            set_signature(raw, root.as_raw());
            set_constants(raw, 0, 19, constants.as_ptr(), 0);
            set_uav(raw, 1, (at >> 32) + 0x50);
            set_uav(raw, 2, at);
            dispatch(raw, 3, 1, 1);
            barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
            copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 1024);
        }
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer of 1024 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 256) };
        let first = ((at >> 32) + 0x50) as u32;
        let mut want = vec![0u32; 256];
        for g in 0..3u32 {
            for i in 0..64u32 {
                want[(16 + g * 64 + i) as usize] = 0x0B00_0000 + i + g * 1000 + first;
            }
        }
        assert_eq!(got, &want[..], "each group stores at its own place, from both root descriptors' dwords");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A GPU-only buffer filled by a copy, moved to a shader-resource state as a title moves it, and read by a translated
    /// program, which reads it through its write view: the host holds it in `UNORDERED_ACCESS` for every shader use, so the
    /// barriers the title records keep it in a state that view allows.
    #[test]
    fn a_buffer_in_a_shader_resource_state_is_read_through_its_write_view() {
        use crate::xs::commands::{Barrier, barriers};
        let Some(d) = title_device() else { return };
        let input = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer(256), 0x400);
        let upload = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3);
        let kinds = |list: &[Barrier]| {
            barriers(list.len() as u32, list.as_ptr())
                .first()
                .iter()
                .map(|b| match b.Type {
                    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
                        // SAFETY: a transition barrier's union member.
                        let t = unsafe { &b.Anonymous.Transition };
                        (b.Type.0, t.StateBefore.0 as u32, t.StateAfter.0 as u32)
                    }
                    _ => (b.Type.0, 0, 0),
                })
                .collect::<Vec<_>>()
        };
        let t = |r: &Unknown, before, after| Barrier::transition(r.as_raw(), 0xffff_ffff, before, after);
        assert_eq!(kinds(&[t(&input, 0x400, 0x40)]), [(0, 0x400, 0x8)], "copy destination to a shader read");
        assert_eq!(kinds(&[t(&input, 0x8, 0xc0)]), [(2, 0, 0)], "a UAV write to a shader read orders, as a UAV barrier");
        assert_eq!(kinds(&[t(&input, 0x40, 0x800)]), [(0, 0x8, 0x800)], "a shader read to a copy source");
        assert_eq!(kinds(&[t(&upload, 0xac3, 0x40)]), [(0, 0xac3, 0x40)], "a buffer shaders can't write keeps the title's states");

        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let mut a = Asm::new();
        a.v("v_lshlrev_b32", 1, &[Int(2), Vgpr(0)]);
        a.global("global_load_dword", 2, 0, 1, Some(Sgpr(0)), 0);
        a.inst(xsemu_shader::testing::op("s_waitcnt"), xsemu_shader::isa::Fields::Sopp { simm16: 0 });
        a.v("v_add_nc_u32", 2, &[Int(1), Vgpr(2)]);
        a.global("global_store_dword", 0, 2, 1, Some(Sgpr(2)), 0);
        let program = NativeProgram {
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2: 4 << 1, threads: [64, 1, 1] }),
            code: a.finish(),
            ..store_ids()
        };
        let cs = container(&program);
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        // SAFETY: a mapped upload buffer of 256 bytes.
        let words = unsafe { std::slice::from_raw_parts_mut(map(&upload).cast::<u32>(), 64) };
        for (i, w) in words.iter_mut().enumerate() {
            *w = 1000 + i as u32;
        }
        let output = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(256), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        let (from, to) = (gpu_address(&input), gpu_address(&output));
        let (q, alloc, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let l = list(&d, DIRECT, &alloc);
        let raw = l.as_raw();
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
        let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) = call(raw, "SetComputeRoot32BitConstants");
        let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
        let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
        let barrier: unsafe extern "system" fn(*mut c_void, u32, *const Barrier) = call(raw, "ResourceBarrier");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            copy(raw, input.as_raw(), 0, upload.as_raw(), 0, 256);
            barrier(raw, 1, &t(&input, 0x400, 0x40));
            set_pipeline(raw, pipeline.as_raw());
            set_signature(raw, root.as_raw());
            set_constants(raw, 0, 4, [from as u32, (from >> 32) as u32, to as u32, (to >> 32) as u32].as_ptr(), 0);
            dispatch(raw, 1, 1, 1);
            barrier(raw, 1, &t(&output, 0x8, 0x800));
            copy(raw, back.as_raw(), 0, output.as_raw(), 0, 256);
        }
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        let want: Vec<u32> = (0..64).map(|i| 1001 + i).collect();
        assert_eq!(got, &want[..]);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A UAV clear of a view in a shader-visible heap writes its values to the memory the view names, uint and float
    /// alike; a clear of a descriptor that names nothing is skipped by name. On a device of its own, so no other test's
    /// sync mirrors its slots or takes its stale ones while it runs.
    #[test]
    fn a_uav_clear_writes_its_values_through_the_view() {
        use crate::xs::failures::count_here as count;
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(512), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(512), 0x400);
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 4,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let make_heap: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let heap = take(unsafe { make_heap(d.as_raw(), &heap_desc, &crate::xs::abi::IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let start: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetGPUDescriptorHandleForHeapStart");
        // SAFETY: the method's shape.
        let first = unsafe { start(heap.as_raw()) };
        let uav: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const crate::xs::views::UavDesc, u64) =
            call(d.as_raw(), "CreateUnorderedAccessView");
        // A raw view of the first half (R32_TYPELESS) and a typed one of the second (R32_FLOAT): buffer views of 64
        // elements.
        let half = |format: u32, at: u32, raw: u32| crate::xs::views::UavDesc { format, dimension: 1, view: [at, 0, 64, 0, 0, 0, raw, 0] };
        // SAFETY: the method's shape, into the heap's first two descriptors.
        unsafe {
            uav(d.as_raw(), memory.as_raw(), std::ptr::null_mut(), &half(39, 0, 1), first);
            uav(d.as_raw(), memory.as_raw(), std::ptr::null_mut(), &half(41, 64, 0), first + 32);
        }
        let before = count("ClearUnorderedAccessViewUint", crate::xs::com::E_NOTIMPL);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let clear_uint: unsafe extern "system" fn(
                *mut c_void,
                u64,
                u64,
                *mut c_void,
                *const [u32; 4],
                u32,
                *const windows::Win32::Foundation::RECT,
            ) = call(raw, "ClearUnorderedAccessViewUint");
            let clear_float: unsafe extern "system" fn(
                *mut c_void,
                u64,
                u64,
                *mut c_void,
                *const [f32; 4],
                u32,
                *const windows::Win32::Foundation::RECT,
            ) = call(raw, "ClearUnorderedAccessViewFloat");
            let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw, "ResourceBarrier");
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
            // SAFETY: the methods' shapes; each view's CPU handle is its slot, as a console heap's is.
            unsafe {
                clear_uint(raw, first, first, memory.as_raw(), &[0x1122_3344, 0, 0, 0], 0, std::ptr::null());
                clear_float(raw, first + 32, first + 32, memory.as_raw(), &[2.5, 0.0, 0.0, 0.0], 0, std::ptr::null());
                clear_uint(raw, first + 64, first + 64, memory.as_raw(), &[7, 7, 7, 7], 0, std::ptr::null());
            }
            // SAFETY: the title device is ours.
            let bindless = &unsafe { crate::xs::com::downcast::<crate::xs::device::Device>(d.as_raw()) }.unwrap().inner.bindless;
            let stale = bindless.take_stale();
            assert!(!stale.contains(&first) && !stale.contains(&(first + 32)), "clears leave the slots' views alone: {stale:x?}");
            // SAFETY: as above.
            unsafe {
                barrier(raw, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
                copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 512);
            }
        });
        // SAFETY: a mapped readback buffer of 512 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 128) };
        assert!(got[..64].iter().all(|&v| v == 0x1122_3344), "{:#x?}", &got[..4]);
        assert!(got[64..].iter().all(|&v| v == 2.5f32.to_bits()), "{:#x?}", &got[64..68]);
        assert_eq!(count("ClearUnorderedAccessViewUint", crate::xs::com::E_NOTIMPL), before + 1, "the empty slot's clear is named");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A UAV clear runs on descriptors of its own, held by the list's allocator: the slot it clears takes no pair (a V#
    /// never does), and a sync before the submit, with a texture mirrored into a new slot meanwhile, can't take the
    /// clear's descriptors, so the clear still writes its value.
    #[test]
    fn a_clear_runs_on_descriptors_of_its_own() {
        use crate::xs::heaps::NULL_PAIR;
        let Some(d) = crate::xs::entry::tests::private_device() else { return };
        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(256), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        let tex = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(64), 0);
        let (_heap, first) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 2);
        let uav: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const crate::xs::views::UavDesc, u64) =
            call(d.as_raw(), "CreateUnorderedAccessView");
        let srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const crate::xs::views::SrvDesc, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        let view = crate::xs::views::UavDesc { format: 39, dimension: 1, view: [0, 0, 64, 0, 0, 0, 1, 0] };
        // SAFETY: the method's shape, into the heap's first descriptor.
        unsafe { uav(d.as_raw(), memory.as_raw(), std::ptr::null_mut(), &view, first) };
        // SAFETY: the title device is ours.
        let device = unsafe { crate::xs::com::downcast::<crate::xs::device::Device>(d.as_raw()) }.unwrap();
        let bindless = &device.inner.bindless;
        let slot = bindless.resolve(first);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let clear: unsafe extern "system" fn(
                *mut c_void,
                u64,
                u64,
                *mut c_void,
                *const [u32; 4],
                u32,
                *const windows::Win32::Foundation::RECT,
            ) = call(raw, "ClearUnorderedAccessViewUint");
            // SAFETY: the method's shape; the view's CPU handle is its slot, as a console heap's is.
            unsafe { clear(raw, first, first, memory.as_raw(), &[0x5566_7788, 0, 0, 0], 0, std::ptr::null()) };
            // SAFETY: the method's shape, into the heap's second descriptor.
            unsafe { srv(d.as_raw(), tex.as_raw(), std::ptr::null(), first + 32) };
            device.inner.sync_descriptors();
            assert_eq!(bindless.host_index(slot), NULL_PAIR, "the cleared V#'s slot takes no pair");
            assert_ne!(bindless.host_index(bindless.resolve(first + 32)), NULL_PAIR, "the texture mirrored meanwhile does");
            transition(l, &memory, 0x8, 0x800);
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
            // SAFETY: the method's shape.
            unsafe { copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 256) };
        });
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        assert!(got.iter().all(|&v| v == 0x5566_7788), "{:#x?}", &got[..4]);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Places a raw UAV of \`bytes\` from \`memory\` on a device of its own, so its raw pages are the only ones, and clears it
    /// to 0x5566_7788 through the view: no resource is behind it. False, skipped, where the host can't open title memory
    /// as a heap.
    fn clear_raw_view(memory: u64, bytes: u64) -> bool {
        use crate::xs::device::{Device, PlacedRaw};
        use crate::xs::failures::count_here as count;
        use crate::xs::views::UavDesc;
        let Some(d) = crate::xs::entry::tests::private_device() else { return false };
        let (_heap, first) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 1);
        let place_raw: unsafe extern "system" fn(*mut c_void, *const D3D12_RESOURCE_DESC, *const PlacedRaw<UavDesc>, u64) =
            call(d.as_raw(), "CreatePlacedRawUnorderedAccessViewX");
        let elements = (bytes / 4) as u32;
        let view = PlacedRaw { view: UavDesc { format: 39, dimension: 1, view: [0, 0, elements, 0, 0, 0, 1, 0] }, address: memory };
        let refused = count(crate::xs::resource::RAW_PAGE_SITE, crate::xs::com::E_NOTIMPL);
        // SAFETY: the method's shape, into the heap's descriptor.
        unsafe { place_raw(d.as_raw(), &buffer_uav(bytes), &view, first) };
        if count(crate::xs::resource::RAW_PAGE_SITE, crate::xs::com::E_NOTIMPL) > refused {
            skip("this host's D3D12 cannot open title memory as a heap");
            return false;
        }
        // SAFETY: the title device is ours.
        let device = unsafe { crate::xs::com::downcast::<Device>(d.as_raw()) }.unwrap();
        assert!(crate::xs::resource::buffer_at(memory).is_none(), "no resource behind the view");
        let pages = bytes.div_ceil(0x1_0000) as usize;
        assert_eq!(device.inner.chunks.raw_census(), (pages, pages), "its raw pages, held by no resource");
        let cleared = crate::xs::failures::count_here("ClearUnorderedAccessViewUint", crate::xs::com::E_NOTIMPL);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let clear: unsafe extern "system" fn(
                *mut c_void,
                u64,
                u64,
                *mut c_void,
                *const [u32; 4],
                u32,
                *const windows::Win32::Foundation::RECT,
            ) = call(raw, "ClearUnorderedAccessViewUint");
            // SAFETY: the method's shape; the view's CPU handle is its slot, as a console heap's is.
            unsafe { clear(raw, first, first, std::ptr::null_mut(), &[0x5566_7788, 0, 0, 0], 0, std::ptr::null()) };
        });
        assert_eq!(crate::xs::failures::count_here("ClearUnorderedAccessViewUint", crate::xs::com::E_NOTIMPL), cleared, "the clear ran");
        crate::xs::entry::tests::assert_no_debug_errors();
        true
    }

    /// A UAV clear of a placed raw buffer view of title memory allocated as one allocation writes its values there
    /// through the buffer over the allocation's chunk, and no further.
    #[test]
    fn a_uav_clear_of_a_raw_buffer_view_writes_the_title_memory_it_names() {
        let mut region = xsemu_memory::Region::reserve(None, 0x10000, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, 0x10000, xsemu_memory::Protect::ReadWrite).unwrap();
        // SAFETY: our committed region of 64 KiB.
        let words = unsafe { std::slice::from_raw_parts_mut(region.base() as *mut u32, 0x4000) };
        words.fill(0xabab_abab);
        if clear_raw_view(region.base(), 256) {
            assert!(words[..64].iter().all(|&v| v == 0x5566_7788), "{:#x?}", &words[..4]);
            assert_eq!(words[64], 0xabab_abab, "and no further");
        }
    }

    /// A UAV clear of a raw buffer view across 64 KiB windows of a section (the pages a raw view holds open a window
    /// each at the default grid) writes all of it, through a window opened over the whole range, and no further.
    #[test]
    fn a_uav_clear_of_a_raw_buffer_view_across_section_windows_writes_all_of_it() {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Memory::*;
        use windows::Win32::System::Threading::GetCurrentProcess;
        use xsemu_memory::sections::{self, Section};
        const TOTAL: usize = 0x4_0000;
        const VIEWED: u64 = 0x2_0000;
        // SAFETY: a pagefile section mapped over a placeholder of its size, both ours.
        let (section, base) = unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE | SEC_COMMIT, 0, TOTAL as u32, None).unwrap();
            let base = VirtualAlloc2(None, None, TOTAL, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS.0, None);
            assert!(!base.is_null());
            let v = MapViewOfFile3(section, None, Some(base), 0, TOTAL, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE.0, None);
            assert_eq!(v.Value, base);
            (section, base as u64)
        };
        assert!(sections::insert(base, TOTAL as u64, Section { id: base, handle: section.0 as isize, size: TOTAL as u64 }, 0));
        // SAFETY: the section's view, all ours.
        let words = unsafe { std::slice::from_raw_parts_mut(base as *mut u32, TOTAL / 4) };
        words.fill(0xabab_abab);
        if clear_raw_view(base, VIEWED) {
            let n = (VIEWED / 4) as usize;
            assert!(
                words[..n].iter().all(|&v| v == 0x5566_7788),
                "the first word left is {:?}",
                words[..n].iter().position(|&v| v != 0x5566_7788)
            );
            assert_eq!(words[n], 0xabab_abab, "and no further");
        }
        sections::remove(base, TOTAL as u64);
        // SAFETY: our view and section, which nothing uses any more.
        unsafe {
            super::unmap_retrying(|| {
                UnmapViewOfFile2(GetCurrentProcess(), MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void }, MEM_PRESERVE_PLACEHOLDER)
            });
            CloseHandle(section).unwrap();
            let _ = VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
        }
    }

    /// `AllocateFromCommandAllocatorX` hands out memory at its alignment that the title writes with the CPU and a
    /// translated program reads at the same address; a reset hands the same memory out again, a request larger than a
    /// chunk gets its own, and an alignment that isn't a power of two gets none.
    #[test]
    fn memory_from_the_allocator_is_written_by_the_cpu_and_read_by_the_gpu_at_one_address() {
        use crate::xs::allocator::BLOCKS_CHUNK;
        let Some(d) = title_device() else { return };
        let (q, alloc, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let l = list(&d, DIRECT, &alloc);
        let raw = l.as_raw();
        type Allocate = unsafe extern "system" fn(*mut c_void, u32, u32) -> *mut c_void;
        let allocate: Allocate = call(raw, "AllocateFromCommandAllocatorX");
        // SAFETY: the method's shape.
        let get = |size: u32, align: u32| unsafe { allocate(raw, size, align) } as u64;
        let first = get(40, 16);
        let second = get(256, 256);
        assert!(first != 0 && first.is_multiple_of(16));
        assert!(second.is_multiple_of(256) && second >= first + 40, "{first:#x} then {second:#x}");
        assert_eq!(get(4, 3), 0, "an alignment that isn't a power of two");
        let large = get(BLOCKS_CHUNK as u32 * 2, 16);
        assert_ne!(large, 0);
        // SAFETY: the allocation's last byte, the title's to write.
        unsafe { *((large + BLOCKS_CHUNK * 2 - 1) as *mut u8) = 1 };
        assert!(crate::xs::resource::buffer_at(second).is_some(), "the memory is a buffer the registry knows");

        // SAFETY: 256 bytes the allocator handed out.
        let words = unsafe { std::slice::from_raw_parts_mut(second as *mut u32, 64) };
        for (i, w) in words.iter_mut().enumerate() {
            *w = 2000 + i as u32;
        }
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let mut a = Asm::new();
        a.v("v_lshlrev_b32", 1, &[Int(2), Vgpr(0)]);
        a.global("global_load_dword", 2, 0, 1, Some(Sgpr(0)), 0);
        a.inst(xsemu_shader::testing::op("s_waitcnt"), xsemu_shader::isa::Fields::Sopp { simm16: 0 });
        a.v("v_add_nc_u32", 2, &[Int(1), Vgpr(2)]);
        a.global("global_store_dword", 0, 2, 1, Some(Sgpr(2)), 0);
        let program = NativeProgram {
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2: 4 << 1, threads: [64, 1, 1] }),
            code: a.finish(),
            ..store_ids()
        };
        let cs = container(&program);
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);
        let output = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(256), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        let to = gpu_address(&output);
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
        let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) = call(raw, "SetComputeRoot32BitConstants");
        let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
        let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            set_pipeline(raw, pipeline.as_raw());
            set_signature(raw, root.as_raw());
            set_constants(raw, 0, 4, [second as u32, (second >> 32) as u32, to as u32, (to >> 32) as u32].as_ptr(), 0);
            dispatch(raw, 1, 1, 1);
        }
        transition(&l, &output, 0x8, 0x800);
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
        // SAFETY: as above.
        unsafe { copy(raw, back.as_raw(), 0, output.as_raw(), 0, 256) };
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        let want: Vec<u32> = (0..64).map(|i| 2001 + i).collect();
        assert_eq!(got, &want[..]);

        assert_eq!(simple(&alloc, "Reset"), S_OK);
        assert_eq!(reset(&l, &alloc), S_OK);
        assert_eq!(get(40, 16), first, "a reset hands the same memory out again");
        assert_eq!(close(&l), S_OK);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A program reaching its memory as a title's does: the V# from its descriptor table, read from the heap's own
    /// bytes through the address directory, then a buffer store through it.
    #[test]
    fn a_translated_pipeline_reads_its_descriptor_table() {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let mut a = Asm::new();
        a.sop1("s_mov_b32", Sgpr(1), Int(0));
        a.smem("s_load_dwordx4", 4, 0, 32, None);
        a.v("v_lshlrev_b32", 1, &[Int(2), Vgpr(0)]);
        a.v("v_add_nc_u32", 2, &[xsemu_shader::isa::Operand::Literal(700), Vgpr(0)]);
        a.buffer("buffer_store_dword", 2, 1, 4, xsemu_shader::isa::Operand::Null, 0, false, true);
        let program = NativeProgram {
            layout: vec![RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 0, slot: 0 }],
            io: StageIo::Cs(ComputeIo { rsrc2: 1 << 1, threads: [64, 1, 1] }),
            code: a.finish(),
            ..store_ids()
        };
        let cs = container(&program);
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(256), 0x8);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 4,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let make_heap: unsafe extern "system" fn(*mut c_void, *const D3D12_DESCRIPTOR_HEAP_DESC, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateDescriptorHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateDescriptorHeap's shape.
        let heap = take(unsafe { make_heap(d.as_raw(), &heap_desc, &crate::xs::abi::IID_DESCRIPTOR_HEAP, &mut out) }, out);
        let start: unsafe extern "system" fn(*mut c_void) -> u64 = call(heap.as_raw(), "GetGPUDescriptorHandleForHeapStart");
        // SAFETY: the method's shape.
        let table = unsafe { start(heap.as_raw()) };
        let uav: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const crate::xs::views::UavDesc, u64) =
            call(d.as_raw(), "CreateUnorderedAccessView");
        let raw = crate::xs::views::UavDesc { format: 27, dimension: 1, view: [0, 0, 64, 0, 0, 0, 1, 0] };
        // SAFETY: the method's shape, into the table's second descriptor, which the program reads at +32.
        unsafe { uav(d.as_raw(), memory.as_raw(), std::ptr::null_mut(), &raw, table + 32) };

        let (q, alloc, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let l = list(&d, DIRECT, &alloc);
        let raw_list = l.as_raw();
        let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw_list, "SetComputeRootSignature");
        let set_heaps: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) = call(raw_list, "SetDescriptorHeaps");
        let set_table: unsafe extern "system" fn(*mut c_void, u32, u64) = call(raw_list, "SetComputeRootDescriptorTable");
        let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw_list, "SetPipelineState");
        let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw_list, "Dispatch");
        let barrier: unsafe extern "system" fn(*mut c_void, u32, *const crate::xs::commands::Barrier) = call(raw_list, "ResourceBarrier");
        let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw_list, "CopyBufferRegion");
        let heaps = [heap.as_raw()];
        // SAFETY: the methods' shapes, with the test's objects.
        unsafe {
            set_signature(raw_list, root.as_raw());
            set_heaps(raw_list, 1, heaps.as_ptr());
            set_table(raw_list, 0, table);
            set_pipeline(raw_list, pipeline.as_raw());
            dispatch(raw_list, 1, 1, 1);
            barrier(raw_list, 1, &crate::xs::commands::Barrier::transition(memory.as_raw(), 0xffff_ffff, 0x8, 0x800));
            copy(raw_list, back.as_raw(), 0, memory.as_raw(), 0, 256);
        }
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        assert_eq!(got, &(700..764).collect::<Vec<u32>>()[..]);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Reads texel `(t & 7, t >> 3)` of the image whose T# is the second of the resource heap root parameter (user data
    /// 2) and writes its four channels to `s[0:1] + 16 * t`, a group of 64 in 32-lane waves.
    fn load_from_the_heap() -> NativeProgram {
        use xsemu_shader::isa::Fields;
        use xsemu_shader::testing::op;
        let mut a = Asm::new();
        a.sop1("s_mov_b32", Sgpr(3), Int(0));
        a.smem("s_load_dwordx8", 8, 2, 32, None);
        a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
        a.v("v_and_b32", 1, &[Int(7), Vgpr(0)]);
        a.v("v_lshrrev_b32", 2, &[Int(3), Vgpr(0)]);
        a.image("image_load", 4, 1, 8, 0, 0xF, 1);
        a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
        a.v("v_lshlrev_b32", 3, &[Int(4), Vgpr(0)]);
        a.global("global_store_dwordx4", 0, 4, 3, Some(Sgpr(0)), 0);
        let param = |root, sgprs, user_data, slot| RootParam { root, table_offset_dwords: 0, sgprs, base_register: 0, user_data, slot };
        NativeProgram {
            layout: vec![param(RootType::Constants, 2, 0, 0), param(RootType::ResourceHeap, 1, 2, 1)],
            io: StageIo::Cs(ComputeIo { rsrc2: 3 << 1, threads: [64, 1, 1] }),
            vgprs: 16,
            sgprs: 16,
            code: a.finish(),
            ..store_ids()
        }
    }

    /// A program that reaches its images through the resource heap root parameter reads the texture whose view the
    /// title wrote in the heap `SetDescriptorHeaps` set; with no heap set, the dispatch fails by name and is dropped.
    #[test]
    fn a_translated_pipeline_reads_images_through_the_resource_heap() {
        use crate::xs::failures::count_here as count;
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let cs = container(&load_from_the_heap());
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(1024), 0x8);
        let at = gpu_address(&memory);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(1024), 0x400);
        let colors = [[1.0f32, 0.0, 0.0, 1.0], [0.25, 0.5, 0.75, 1.0]];
        let textures = colors.map(|_| committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(8), 0x4));
        let rtvs = [rtv_heap(&d), rtv_heap(&d)];
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        let (heap, first) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 2);
        let make_srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        for (k, (t, (_, rtv))) in textures.iter().zip(&rtvs).enumerate() {
            // SAFETY: the methods' shapes; the views of image `k` land in its RTV heap and in slot `k` of the heap.
            unsafe {
                make_rtv(d.as_raw(), t.as_raw(), std::ptr::null(), *rtv);
                make_srv(d.as_raw(), t.as_raw(), std::ptr::null(), first + 32 * k as u64);
            }
        }

        let dispatch_with = |heap: Option<&Unknown>| {
            run(&d, DIRECT, |l| {
                let raw = l.as_raw();
                let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                    call(raw, "ClearRenderTargetView");
                let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
                let set_heaps: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) = call(raw, "SetDescriptorHeaps");
                let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                    call(raw, "SetComputeRoot32BitConstants");
                let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
                let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
                let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
                for ((t, (_, rtv)), color) in textures.iter().zip(&rtvs).zip(&colors) {
                    // SAFETY: ClearRenderTargetView's shape, through the texture's view.
                    unsafe { clear(raw, *rtv, color, 0, std::ptr::null()) };
                    transition(l, t, 0x4, 0x40);
                }
                // SAFETY: the methods' shapes, with the test's objects.
                unsafe {
                    set_signature(raw, root.as_raw());
                    if let Some(h) = heap {
                        set_heaps(raw, 1, [h.as_raw()].as_ptr());
                    }
                    set_constants(raw, 0, 2, [at as u32, (at >> 32) as u32].as_ptr(), 0);
                    set_pipeline(raw, pipeline.as_raw());
                    dispatch(raw, 1, 1, 1);
                }
                for t in &textures {
                    transition(l, t, 0x40, 0x4);
                }
                transition(l, &memory, 0x8, 0x800);
                // SAFETY: CopyBufferRegion's shape.
                unsafe { copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 1024) };
                transition(l, &memory, 0x800, 0x8);
            });
            // SAFETY: a mapped readback buffer of 1024 bytes the GPU is done with.
            unsafe { std::slice::from_raw_parts(map(&back).cast::<f32>(), 256) }.to_vec()
        };

        const SITE: &str = "command list::Dispatch";
        let refused = count(SITE, E_INVALIDARG);
        let unset = dispatch_with(None);
        assert!(count(SITE, E_INVALIDARG) > refused, "a dispatch reading images through no heap fails by name");
        assert!(unset.iter().all(|&x| x == 0.0), "and runs nothing");

        let got = dispatch_with(Some(&heap));
        let want = colors[1].map(|c| (c * 255.0).round() / 255.0);
        for (t, texel) in got.chunks(4).enumerate() {
            assert!(texel.iter().zip(&want).all(|(g, w)| (g - w).abs() < 1e-6), "thread {t}: {texel:?}, not {want:?}");
        }
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A program that changes the T# it read from the heap with scalar ALU reaches the image through the dynamic table:
    /// the first dispatch finds the words in no entry, reads 0 and asks for them; the host mirrors them at the next
    /// submission, and the dispatch after it reads the texture.
    #[test]
    fn a_descriptor_the_program_changes_is_looked_up_by_its_words() {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        use xsemu_shader::isa::Fields;
        use xsemu_shader::testing::op;
        let mut a = Asm::new();
        a.sop1("s_mov_b32", Sgpr(3), Int(0));
        a.smem("s_load_dwordx8", 8, 2, 32, None);
        a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
        a.sop2("s_or_b32", Sgpr(15), Sgpr(15), Int(0));
        a.v("v_and_b32", 1, &[Int(7), Vgpr(0)]);
        a.v("v_lshrrev_b32", 2, &[Int(3), Vgpr(0)]);
        a.image("image_load", 4, 1, 8, 0, 0xF, 1);
        a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
        a.v("v_lshlrev_b32", 3, &[Int(4), Vgpr(0)]);
        a.global("global_store_dwordx4", 0, 4, 3, Some(Sgpr(0)), 0);
        let program = NativeProgram { code: a.finish(), ..load_from_the_heap() };
        let cs = container(&program);
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(1024), 0x8);
        let at = gpu_address(&memory);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(1024), 0x400);
        let color = [0.25f32, 0.5, 0.75, 1.0];
        let texture = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(8), 0x4);
        let (_rtv_heap, rtv) = rtv_heap(&d);
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        let (heap, first) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 2);
        let make_srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        // SAFETY: the methods' shapes; the texture's views land in its RTV heap and in slot 1 of the heap.
        unsafe {
            make_rtv(d.as_raw(), texture.as_raw(), std::ptr::null(), rtv);
            make_srv(d.as_raw(), texture.as_raw(), std::ptr::null(), first + 32);
        }
        let dispatch = || {
            run(&d, DIRECT, |l| {
                let raw = l.as_raw();
                let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                    call(raw, "ClearRenderTargetView");
                let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
                let set_heaps: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) = call(raw, "SetDescriptorHeaps");
                let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                    call(raw, "SetComputeRoot32BitConstants");
                let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
                let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
                let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
                // SAFETY: ClearRenderTargetView's shape, through the texture's view.
                unsafe { clear(raw, rtv, &color, 0, std::ptr::null()) };
                transition(l, &texture, 0x4, 0x40);
                // SAFETY: the methods' shapes, with the test's objects.
                unsafe {
                    set_signature(raw, root.as_raw());
                    set_heaps(raw, 1, [heap.as_raw()].as_ptr());
                    set_constants(raw, 0, 2, [at as u32, (at >> 32) as u32].as_ptr(), 0);
                    set_pipeline(raw, pipeline.as_raw());
                    dispatch(raw, 1, 1, 1);
                }
                transition(l, &texture, 0x40, 0x4);
                transition(l, &memory, 0x8, 0x800);
                // SAFETY: CopyBufferRegion's shape.
                unsafe { copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 1024) };
                transition(l, &memory, 0x800, 0x8);
            });
            // SAFETY: a mapped readback buffer of 1024 bytes the GPU is done with.
            unsafe { std::slice::from_raw_parts(map(&back).cast::<f32>(), 256) }.to_vec()
        };

        let asked = dispatch();
        assert!(asked.iter().all(|&x| x == 0.0), "words in no entry read the null descriptor: {:?}", &asked[..4]);
        let got = dispatch();
        let want = color.map(|c| (c * 255.0).round() / 255.0);
        for (t, texel) in got.chunks(4).enumerate() {
            assert!(texel.iter().zip(&want).all(|(g, w)| (g - w).abs() < 1e-6), "thread {t}: {texel:?}, not {want:?}");
        }
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A read whose T# the program chooses as it runs (from the heap at an SGPR offset) at the slot of a store the run
    /// doesn't reach, in a build that isn't for a bind's shape (as every pipeline built at creation is): built for every
    /// case, not `Known::images_common`, it reads the texture through the write view there and reports nothing, though
    /// the program has a tag to report by.
    #[test]
    fn a_read_at_a_stores_slot_chosen_as_the_program_runs_reads_the_write_view_in_a_build_for_every_case() {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        use xsemu_shader::isa::Fields;
        use xsemu_shader::testing::op;
        let mut a = Asm::new();
        let skip = a.label();
        a.sop1("s_mov_b32", Sgpr(3), Int(0));
        a.v("v_mov_b32", 5, &[Int(32)]);
        a.v("v_readfirstlane_b32", 20, &[Vgpr(5)]);
        a.smem("s_load_dwordx8", 8, 2, 32, None);
        a.smem("s_load_dwordx8", 24, 2, 0, Some(Sgpr(20)));
        a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
        a.v("v_and_b32", 1, &[Int(7), Vgpr(0)]);
        a.v("v_lshrrev_b32", 2, &[Int(3), Vgpr(0)]);
        a.image("image_load", 4, 1, 24, 0, 0xF, 1);
        a.inst(op("s_waitcnt"), Fields::Sopp { simm16: 0 });
        a.v("v_lshlrev_b32", 3, &[Int(4), Vgpr(0)]);
        a.global("global_store_dwordx4", 0, 4, 3, Some(Sgpr(0)), 0);
        a.sopc("s_cmp_lg_u32", Sgpr(20), Int(0));
        a.branch("s_cbranch_scc1", skip);
        a.image("image_store", 4, 1, 8, 0, 0xF, 1);
        a.place(skip);
        let program = NativeProgram { code: a.finish(), ..load_from_the_heap() };
        let tag = xsemu_shader::translate::report_tag(&program).expect("a read that reports");
        let cs = container(&program);
        let root = signature(&d);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(1024), 0x8);
        let at = gpu_address(&memory);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(1024), 0x400);
        let color = [0.25f32, 0.5, 0.75, 1.0];
        let writable = D3D12_RESOURCE_DESC {
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..target(8)
        };
        let texture = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &writable, 0x4);
        let (_rtv_heap, rtv) = rtv_heap(&d);
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        let (heap, first) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 2);
        let make_srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        // SAFETY: the methods' shapes; the texture's views land in its RTV heap and in slot 1 of the heap.
        unsafe {
            make_rtv(d.as_raw(), texture.as_raw(), std::ptr::null(), rtv);
            make_srv(d.as_raw(), texture.as_raw(), std::ptr::null(), first + 32);
        }
        let dispatch = || {
            run(&d, DIRECT, |l| {
                let raw = l.as_raw();
                let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                    call(raw, "ClearRenderTargetView");
                let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
                let set_heaps: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) = call(raw, "SetDescriptorHeaps");
                let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                    call(raw, "SetComputeRoot32BitConstants");
                let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
                let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
                let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
                // SAFETY: ClearRenderTargetView's shape, through the texture's view.
                unsafe { clear(raw, rtv, &color, 0, std::ptr::null()) };
                transition(l, &texture, 0x4, 0x40);
                // SAFETY: the methods' shapes, with the test's objects.
                unsafe {
                    set_signature(raw, root.as_raw());
                    set_heaps(raw, 1, [heap.as_raw()].as_ptr());
                    set_constants(raw, 0, 2, [at as u32, (at >> 32) as u32].as_ptr(), 0);
                    set_pipeline(raw, pipeline.as_raw());
                    dispatch(raw, 1, 1, 1);
                }
                transition(l, &texture, 0x40, 0x4);
                transition(l, &memory, 0x8, 0x800);
                // SAFETY: CopyBufferRegion's shape.
                unsafe { copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 1024) };
                transition(l, &memory, 0x800, 0x8);
            });
            // SAFETY: a mapped readback buffer of 1024 bytes the GPU is done with.
            unsafe { std::slice::from_raw_parts(map(&back).cast::<f32>(), 256) }.to_vec()
        };

        let want = color.map(|c| (c * 255.0).round() / 255.0);
        for _ in 0..2 {
            let got = dispatch();
            for (t, texel) in got.chunks(4).enumerate() {
                assert!(texel.iter().zip(&want).all(|(g, w)| (g - w).abs() < 1e-6), "thread {t}: {texel:?}, not {want:?}");
            }
        }
        assert!(!super::bindless_of(&d).reported(tag), "a build for every case reports nothing");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A program that reaches its images through a descriptor table the title wrote in its own memory, in no
    /// shader-visible heap, reads the texture whose view the table holds: the table is mirrored for the lists that bind
    /// it, its length from the root signature's range. A root signature that doesn't describe the table leaves the
    /// dispatch failing by name.
    #[test]
    fn a_translated_pipeline_reads_images_through_a_table_in_title_memory() {
        use crate::xs::failures::count_here as count;
        use crate::xs::rootsig::{Body, Param, Range, RootSig, V1_1};
        let Some(d) = title_device() else { return };
        if let Some(lacks) = host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let param = |root, sgprs, user_data, slot| RootParam { root, table_offset_dwords: 0, sgprs, base_register: 0, user_data, slot };
        let program =
            NativeProgram { layout: vec![param(RootType::Constants, 2, 0, 0), param(RootType::Table, 1, 2, 1)], ..load_from_the_heap() };
        let cs = container(&program);
        let described = RootSig {
            version: V1_1,
            flags: 0,
            params: vec![
                Param { visibility: 0, body: Body::Constants { register: 0, space: 0, count: 2 } },
                Param { visibility: 0, body: Body::Table(vec![Range { kind: 0, count: 2, base: 0, space: 0, flags: 0, offset: 0 }]) },
            ],
            samplers: Vec::new(),
        }
        .to_container();
        let make_root: unsafe extern "system" fn(*mut c_void, u32, *const u8, usize, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateRootSignature");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateRootSignature's shape.
        let root = take(unsafe { make_root(d.as_raw(), 0, described.as_ptr(), described.len(), &IID_ROOT_SIGNATURE, &mut out) }, out);
        let create: Create = call(d.as_raw(), "CreateComputePipelineState");
        let mut out = std::ptr::null_mut();
        // SAFETY: the method's shape.
        let pipeline = take(unsafe { create(d.as_raw(), &desc(&root, &cs), &IID_PIPELINE_STATE, &mut out) }, out);
        let undescribed = signature(&d);
        let mut out = std::ptr::null_mut();
        // SAFETY: as above.
        let blind = take(unsafe { create(d.as_raw(), &desc(&undescribed, &cs), &IID_PIPELINE_STATE, &mut out) }, out);

        let memory = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &buffer_uav(1024), 0x8);
        let at = gpu_address(&memory);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(1024), 0x400);
        let colors = [[1.0f32, 0.0, 0.0, 1.0], [0.25, 0.5, 0.75, 1.0]];
        let textures = colors.map(|_| committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(8), 0x4));
        let rtvs = [rtv_heap(&d), rtv_heap(&d)];
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        let (_heap, first) = descriptor_heap(&d, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, 2);
        let make_srv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) =
            call(d.as_raw(), "CreateShaderResourceView");
        for (k, (t, (_, rtv))) in textures.iter().zip(&rtvs).enumerate() {
            // SAFETY: the methods' shapes; the views of image `k` land in its RTV heap and in slot `k` of the heap.
            unsafe {
                make_rtv(d.as_raw(), t.as_raw(), std::ptr::null(), *rtv);
                make_srv(d.as_raw(), t.as_raw(), std::ptr::null(), first + 32 * k as u64);
            }
        }
        let mut own = xsemu_memory::Region::reserve_below(u32::MAX.into(), 0x10000, xsemu_telemetry::Owner::TitleGraphics, false).unwrap();
        own.commit(0, 0x10000, xsemu_memory::Protect::ReadWrite).unwrap();
        let table = own.base() + 0x340;
        // SAFETY: the heap's two descriptors, copied into committed memory of our own, as titles copy them.
        unsafe { std::ptr::copy_nonoverlapping(first as *const u8, table as *mut u8, 64) };

        let record = |l: &Unknown, pipeline: &Unknown, root: &Unknown| {
            let raw = l.as_raw();
            let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                call(raw, "ClearRenderTargetView");
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetComputeRootSignature");
            let set_table: unsafe extern "system" fn(*mut c_void, u32, u64) = call(raw, "SetComputeRootDescriptorTable");
            let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                call(raw, "SetComputeRoot32BitConstants");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let dispatch: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = call(raw, "Dispatch");
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
            for ((t, (_, rtv)), color) in textures.iter().zip(&rtvs).zip(&colors) {
                // SAFETY: ClearRenderTargetView's shape, through the texture's view.
                unsafe { clear(raw, *rtv, color, 0, std::ptr::null()) };
                transition(l, t, 0x4, 0x40);
            }
            // SAFETY: the methods' shapes, with the test's objects; the second dispatch binds the table again.
            unsafe {
                set_signature(raw, root.as_raw());
                set_constants(raw, 0, 2, [at as u32, (at >> 32) as u32].as_ptr(), 0);
                set_table(raw, 1, table);
                set_pipeline(raw, pipeline.as_raw());
                dispatch(raw, 1, 1, 1);
                dispatch(raw, 1, 1, 1);
            }
            for t in &textures {
                transition(l, t, 0x40, 0x4);
            }
            transition(l, &memory, 0x8, 0x800);
            // SAFETY: CopyBufferRegion's shape.
            unsafe { copy(raw, back.as_raw(), 0, memory.as_raw(), 0, 1024) };
            transition(l, &memory, 0x800, 0x8);
        };
        // SAFETY: a mapped readback buffer of 1024 bytes the GPU is done with.
        let read = || unsafe { std::slice::from_raw_parts(map(&back).cast::<f32>(), 256) }.to_vec();
        let texel = |k: usize| colors[k].map(|c| (c * 255.0).round() / 255.0);
        let check = |got: &[f32], k: usize, what: &str| {
            let want = texel(k);
            for (t, x) in got.chunks(4).enumerate() {
                assert!(x.iter().zip(&want).all(|(g, w)| (g - w).abs() < 1e-6), "{what}, thread {t}: {x:?}, not {want:?}");
            }
        };

        const SITE: &str = "command list::Dispatch";
        let refused = count(SITE, E_INVALIDARG);
        run(&d, DIRECT, |l| record(l, &blind, &undescribed));
        assert!(count(SITE, E_INVALIDARG) > refused, "a table the root signature doesn't describe fails by name");
        assert!(read().iter().all(|&x| x == 0.0), "and runs nothing");

        let (q, a, f) = (queue(&d, DIRECT), allocator(&d, DIRECT), fence(&d));
        let mut fenced = 0;
        let mut round = |what: &str, k: usize| {
            let l = list(&d, DIRECT, &a);
            record(&l, &pipeline, &root);
            assert_eq!(close(&l), S_OK);
            execute(&q, &[&l]);
            fenced += 1;
            signal(&q, &f, fenced);
            wait_cpu(&f, fenced);
            check(&read(), k, what);
        };
        let set_slot = |k: u64| {
            // SAFETY: descriptor `k` of the heap into the table's second slot, both in committed memory.
            unsafe { std::ptr::copy_nonoverlapping((first + 32 * k) as *const u8, (table + 32) as *mut u8, 32) };
        };
        round("the table as written", 1);
        set_slot(0);
        round("the table rewritten, on the same allocator", 0);
        let reset: unsafe extern "system" fn(*mut c_void) -> Hresult = call(a.as_raw(), "Reset");
        // SAFETY: Reset's shape; the GPU is done with the allocator's lists.
        assert_eq!(unsafe { reset(a.as_raw()) }, S_OK);
        set_slot(1);
        round("after the allocator's reset", 1);
        crate::xs::entry::tests::assert_no_debug_errors();
    }
}

mod graphics {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::core::Interface;

    use super::*;
    use crate::xs::compute::subobject;
    use crate::xs::graphics::{Stage, stream};
    use crate::xs::pipeline::{graphics_root, host_graphics};

    const VS: &str = "cbuffer U : register(b0) { float4 offset; };
        float4 main(uint id : SV_VertexID) : SV_Position {
            float2 p = float2((id << 1) & 2, id & 2);
            return float4(p * float2(2, -2) + float2(-1, 1) + offset.xy, 0.5, 1);
        }";
    const PS: &str = "cbuffer U : register(b0) { float4 color; }; float4 main() : SV_Target { return color; }";

    /// A title's graphics stream: one RGBA8 target blending the source by its alpha, no culling, no depth.
    fn title_stream() -> Vec<u8> {
        let mut s = Vec::new();
        let mut sub = |kind: u32, align: usize, words: &[u32]| {
            s.extend_from_slice(&kind.to_le_bytes());
            s.resize(s.len().next_multiple_of(align), 0);
            s.extend(words.iter().flat_map(|w| w.to_le_bytes()));
            s.resize(s.len().next_multiple_of(8), 0);
        };
        sub(subobject::VS, 8, &[1, 0, 1, 0]);
        sub(subobject::PS, 8, &[1, 0, 1, 0]);
        let mut blend = vec![0, 0, 1, 0, 5, 6, 1, 2, 1, 1, 4, 0xF];
        blend.resize(82, 0);
        sub(subobject::BLEND, 4, &blend);
        sub(subobject::RASTERIZER, 4, &[3, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        sub(subobject::DEPTH_STENCIL, 4, &[0, 0, 8, 0, 0, 1, 1, 1, 8, 1, 1, 1, 8]);
        sub(subobject::RENDER_TARGET_FORMATS, 4, &[DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32, 0, 0, 0, 0, 0, 0, 0, 1]);
        s
    }

    /// A title's graphics stream becomes a host pipeline against the graphics root signature that draws as described:
    /// the vertex stage's `b0` moves the triangle off the target's left half, the pixel stage's `b0` gives its colour,
    /// blended over the clear colour by its alpha.
    #[test]
    fn a_graphics_stream_becomes_a_host_pipeline_that_draws_as_described() {
        let Some(d) = title_device() else { return };
        if let Some(lacks) = super::compute::host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        // SAFETY: the title's device is ours.
        let device = &unsafe { super::super::com::downcast::<super::super::device::Device>(d.as_raw()) }.unwrap().inner;
        let host = device.gpu.device.clone();
        let (vs, ps) = (crate::shader::compile(VS, "main", "vs_5_1").unwrap(), crate::shader::compile(PS, "main", "ps_5_1").unwrap());
        let g = stream(&title_stream()).unwrap();
        let pso = host_graphics(device, &g, &[(Stage::Vertex, &vs), (Stage::Pixel, &ps)]).unwrap();
        let root = graphics_root(device).unwrap();

        let heap = |kind| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let buffer = |bytes: u64| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let target_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 16,
            Height: 16,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let (mut target, mut constants, mut back): (Option<ID3D12Resource>, Option<ID3D12Resource>, Option<ID3D12Resource>) =
            (None, None, None);
        let got = {
            // SAFETY: valid descriptions and out pointers, host objects that live until the fence below.
            unsafe {
                let none = D3D12_HEAP_FLAG_NONE;
                host.CreateCommittedResource(
                    &heap(D3D12_HEAP_TYPE_DEFAULT),
                    none,
                    &target_desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    None,
                    &mut target,
                )
                .unwrap();
                host.CreateCommittedResource(
                    &heap(D3D12_HEAP_TYPE_UPLOAD),
                    none,
                    &buffer(512),
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut constants,
                )
                .unwrap();
                host.CreateCommittedResource(
                    &heap(D3D12_HEAP_TYPE_READBACK),
                    none,
                    &buffer(4096),
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut back,
                )
                .unwrap();
                let (target, constants, back) = (target.unwrap(), constants.unwrap(), back.unwrap());
                let mut at = std::ptr::null_mut();
                constants.Map(0, None, Some(&mut at)).unwrap();
                let words = std::slice::from_raw_parts_mut(at.cast::<f32>(), 128);
                words[..4].copy_from_slice(&[1.0, 0.0, 0.0, 0.0]);
                words[64..68].copy_from_slice(&[1.0, 0.0, 0.0, 0.5]);
                let rtvs: ID3D12DescriptorHeap = host
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                        NumDescriptors: 1,
                        ..Default::default()
                    })
                    .unwrap();
                let rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
                host.CreateRenderTargetView(&target, None, rtv);
                let q: ID3D12CommandQueue = host.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
                let alloc: ID3D12CommandAllocator = host.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let l: ID3D12GraphicsCommandList = host.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).unwrap();
                l.ClearRenderTargetView(rtv, &[0.0, 0.0, 1.0, 1.0], None);
                l.OMSetRenderTargets(1, Some(&rtv), false, None);
                l.RSSetViewports(&[D3D12_VIEWPORT { Width: 16.0, Height: 16.0, MaxDepth: 1.0, ..Default::default() }]);
                l.RSSetScissorRects(&[windows::Win32::Foundation::RECT { right: 16, bottom: 16, ..Default::default() }]);
                l.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                l.SetDescriptorHeaps(&[Some(device.bindless.heap.clone()), Some(device.bindless.sampler_heap.clone())]);
                l.SetGraphicsRootSignature(&root);
                let base = constants.GetGPUVirtualAddress();
                for (param, stage) in Stage::ALL.iter().enumerate() {
                    let cb = if *stage == Stage::Pixel { base + 256 } else { base };
                    l.SetGraphicsRootConstantBufferView(param as u32, cb);
                }
                l.SetGraphicsRootConstantBufferView(Stage::ALL.len() as u32, base);
                l.DrawInstanced(3, 1, 0, 0);
                l.ResourceBarrier(&[crate::d3d::transition(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: 16,
                        Height: 16,
                        Depth: 1,
                        RowPitch: 256,
                    },
                };
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&back),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&target),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                l.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                l.Close().unwrap();
                q.ExecuteCommandLists(&[Some(l.cast().unwrap())]);
                let done: ID3D12Fence = host.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                q.Signal(&done, 1).unwrap();
                done.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
                let mut at = std::ptr::null_mut();
                back.Map(0, None, Some(&mut at)).unwrap();
                std::slice::from_raw_parts(at.cast::<u8>(), 4096).to_vec()
            }
        };
        let pixel = |x: usize, y: usize| &got[y * 256 + x * 4..][..4];
        assert_eq!(pixel(3, 8), [0, 0, 255, 255], "left of the moved triangle: the clear colour");
        let blended = pixel(12, 8);
        assert!(blended[0].abs_diff(128) <= 1 && blended[1] == 0 && blended[2].abs_diff(128) <= 1, "{blended:?}");
        assert!(blended[3].abs_diff(128) <= 1, "alpha by ONE and ZERO: {blended:?}");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// A title's draws through its graphics list: render targets, viewports, scissors, a depth-bounds range, topology
    /// and an index buffer from the list's state (the sample mask and Z-order hint taken and dropped), each stage's `b0` from its own layout over the graphics root arguments, a non-indexed and
    /// an indexed draw. The pipeline's shaders are host-built, as the translator has no vertex stage yet.
    #[test]
    fn draws_take_the_lists_state_and_each_stages_root_arguments() {
        use super::compute::signature;
        use super::resources::{DIRECT, buffer, committed, gpu_address, map, rtv_heap, run, target, transition};
        use crate::xs::com::ComPtr;
        use crate::xs::device::Device;
        use crate::xs::pipeline::PipelineState;
        use xsemu_shader::container::native::{RootParam, RootType};

        let Some(d) = title_device() else { return };
        if let Some(lacks) = super::compute::host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        // SAFETY: the title's device is ours.
        let device = unsafe { ComPtr::<Device>::from_title(d.as_raw()) }.unwrap();
        let (vs, ps) = (crate::shader::compile(VS, "main", "vs_5_1").unwrap(), crate::shader::compile(PS, "main", "ps_5_1").unwrap());
        let host = host_graphics(&device.inner, &stream(&title_stream()).unwrap(), &[(Stage::Vertex, &vs), (Stage::Pixel, &ps)]).unwrap();
        let constants =
            |slot| vec![RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot }];
        let pso: Unknown =
            ComPtr::new(PipelineState::graphics_for_tests(device, host, vec![(Stage::Vertex, constants(0)), (Stage::Pixel, constants(1))]))
                .into();

        let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(16), 0x4);
        let (_rtvs, rtv) = rtv_heap(&d);
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: the method's shape.
        unsafe { make_rtv(d.as_raw(), rt.as_raw(), std::ptr::null(), rtv) };
        let indices = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3);
        // SAFETY: a mapped upload buffer of 256 bytes.
        unsafe { std::ptr::copy_nonoverlapping([0u32, 1, 2].as_ptr(), map(&indices).cast(), 3) };
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(4096), 0x400);
        let root = signature(&d);
        let f = |v: [f32; 4]| v.map(f32::to_bits);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                call(raw, "ClearRenderTargetView");
            let targets: unsafe extern "system" fn(*mut c_void, u32, *const u64, i32, *const u64) = call(raw, "OMSetRenderTargets");
            let viewports: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_VIEWPORT) = call(raw, "RSSetViewports");
            let scissors: unsafe extern "system" fn(*mut c_void, u32, *const windows::Win32::Foundation::RECT) =
                call(raw, "RSSetScissorRects");
            let topology: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "IASetPrimitiveTopology");
            let index: unsafe extern "system" fn(*mut c_void, *const [u64; 2]) = call(raw, "IASetIndexBuffer");
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetGraphicsRootSignature");
            let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                call(raw, "SetGraphicsRoot32BitConstants");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let draw: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32) = call(raw, "DrawInstanced");
            let draw_indexed: unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32) = call(raw, "DrawIndexedInstanced");
            let depth_bounds: unsafe extern "system" fn(*mut c_void, f32, f32) = call(raw, "OMSetDepthBoundsX");
            let sample_mask: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "OMSetSampleMaskX");
            let force_z_order: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "SetPixelShaderDepthForceZOrderX");
            // SAFETY: the methods' shapes, with the test's objects.
            unsafe {
                clear(raw, rtv, &[0.0, 0.0, 1.0, 1.0], 0, std::ptr::null());
                targets(raw, 1, &rtv, 0, std::ptr::null());
                viewports(raw, 1, &D3D12_VIEWPORT { Width: 16.0, Height: 16.0, MaxDepth: 1.0, ..Default::default() });
                scissors(raw, 1, &windows::Win32::Foundation::RECT { right: 16, bottom: 16, ..Default::default() });
                depth_bounds(raw, 0.25, 0.75);
                sample_mask(raw, u32::MAX);
                force_z_order(raw, 1);
                topology(raw, 4);
                set_signature(raw, root.as_raw());
                set_pipeline(raw, pso.as_raw());
                set_constants(raw, 0, 4, f([1.0, 0.0, 0.0, 0.0]).as_ptr(), 0);
                set_constants(raw, 1, 4, f([1.0, 0.0, 0.0, 1.0]).as_ptr(), 0);
                draw(raw, 3, 1, 0, 0);
                set_constants(raw, 0, 4, f([-2.0, 0.0, 0.0, 0.0]).as_ptr(), 0);
                set_constants(raw, 1, 4, f([0.0, 1.0, 0.0, 1.0]).as_ptr(), 0);
                index(raw, &[gpu_address(&indices), 12 | 42 << 32]);
                draw_indexed(raw, 3, 1, 0, 0, 0);
            }
            use crate::xs::list::List;
            // SAFETY: the test's graphics list.
            let list = unsafe { &*raw.cast::<crate::xs::com::Com<crate::xs::list::GraphicsList>>() };
            let state = list.inner.rec().draw_state_now();
            assert_eq!((state.depth_bounds, state.applied), (Some([0.25, 0.75]), true), "the range kept and applied with the draws");
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
            // SAFETY: a feature query into a struct of its size.
            let tested = unsafe {
                super::super::entry::tests::host_device().unwrap().CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS2,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                )
            }
            .is_ok()
                && options.DepthBoundsTestSupported.as_bool();
            let logged = crate::xs::failures::count_here("ID3D12GraphicsCommandList::OMSetDepthBoundsX", super::super::com::E_NOTIMPL);
            assert!(!tested || logged == 0, "a host with the test gets the range, not a failure");
            transition(l, &rt, 0x4, 0x800);
            #[repr(C)]
            struct Location {
                resource: *mut c_void,
                kind: u32,
                pad: u32,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            }
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: 16,
                    Height: 16,
                    Depth: 1,
                    RowPitch: 256,
                },
            };
            let src = Location { resource: rt.as_raw(), kind: 0, pad: 0, footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default() };
            let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(raw, "CopyTextureRegion");
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(raw, &dst, 0, 0, 0, &src, std::ptr::null()) };
            transition(l, &rt, 0x800, 0x4);
        });
        // SAFETY: a mapped readback buffer the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back), 4096) };
        let pixel = |x: usize, y: usize| &got[y * 256 + x * 4..][..4];
        assert_eq!(pixel(12, 8), [255, 0, 0, 255], "the first draw, moved right by the vertex stage's b0, red from the pixel stage's");
        assert_eq!(pixel(3, 8), [0, 255, 0, 255], "the indexed draw, moved left, green");
        assert_eq!(pixel(3, 15), [0, 0, 255, 255], "where neither draws, the clear colour");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// `IASetVertexBuffers` reaches `b1` as the contract lays it out: slot `k`'s V# in row `VERTEX_BUFFERS_DWORD / 4 + k`
    /// (its size in the third dword, its stride in the second's high half), the draw's first instance at
    /// `START_INSTANCE_DWORD`. A pixel stage reads them back as its colour.
    #[test]
    fn vertex_buffers_and_the_first_instance_reach_b1() {
        use super::compute::signature;
        use super::resources::{DIRECT, buffer, committed, gpu_address, map, rtv_heap, run, target, transition};
        use crate::xs::com::ComPtr;
        use crate::xs::device::Device;
        use crate::xs::pipeline::PipelineState;
        use xsemu_shader::binding::Bindings;
        use xsemu_shader::container::native::{RootParam, RootType};

        let Some(d) = title_device() else { return };
        if let Some(lacks) = super::compute::host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        let rows = Bindings::DWORDS / 4;
        let (vb_row, first) = (Bindings::VERTEX_BUFFERS_DWORD / 4 + 2, Bindings::START_INSTANCE_DWORD);
        let ps = format!(
            "cbuffer B : register(b1) {{ uint4 rows[{rows}]; }};
            float4 main() : SV_Target {{
                uint4 v = rows[{vb_row}];
                uint start = rows[{}][{}];
                return float4(v.z / 255.0, (v.y >> 16) / 255.0, start * 10 / 255.0, 1);
            }}",
            first / 4,
            first % 4
        );
        // SAFETY: the title's device is ours.
        let device = unsafe { ComPtr::<Device>::from_title(d.as_raw()) }.unwrap();
        let (vs, ps) = (crate::shader::compile(VS, "main", "vs_5_1").unwrap(), crate::shader::compile(&ps, "main", "ps_5_1").unwrap());
        let host = host_graphics(&device.inner, &stream(&title_stream()).unwrap(), &[(Stage::Vertex, &vs), (Stage::Pixel, &ps)]).unwrap();
        let constants =
            vec![RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 }];
        let pso: Unknown =
            ComPtr::new(PipelineState::graphics_for_tests(device, host, vec![(Stage::Vertex, constants), (Stage::Pixel, Vec::new())]))
                .into();

        let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(16), 0x4);
        let (_rtvs, rtv) = rtv_heap(&d);
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: the method's shape.
        unsafe { make_rtv(d.as_raw(), rt.as_raw(), std::ptr::null(), rtv) };
        let vertices = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(4096), 0x400);
        let root = signature(&d);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let targets: unsafe extern "system" fn(*mut c_void, u32, *const u64, i32, *const u64) = call(raw, "OMSetRenderTargets");
            let viewports: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_VIEWPORT) = call(raw, "RSSetViewports");
            let scissors: unsafe extern "system" fn(*mut c_void, u32, *const windows::Win32::Foundation::RECT) =
                call(raw, "RSSetScissorRects");
            let topology: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "IASetPrimitiveTopology");
            let vertex_buffers: unsafe extern "system" fn(*mut c_void, u32, u32, *const [u64; 2]) = call(raw, "IASetVertexBuffers");
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetGraphicsRootSignature");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let draw: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32) = call(raw, "DrawInstanced");
            // SAFETY: the methods' shapes, with the test's objects.
            unsafe {
                targets(raw, 1, &rtv, 0, std::ptr::null());
                viewports(raw, 1, &D3D12_VIEWPORT { Width: 16.0, Height: 16.0, MaxDepth: 1.0, ..Default::default() });
                scissors(raw, 1, &windows::Win32::Foundation::RECT { right: 16, bottom: 16, ..Default::default() });
                topology(raw, 4);
                set_signature(raw, root.as_raw());
                set_pipeline(raw, pso.as_raw());
                vertex_buffers(raw, 2, 1, &[gpu_address(&vertices), 128 | 64 << 32]);
                draw(raw, 3, 1, 0, 7);
            }
            transition(l, &rt, 0x4, 0x800);
            #[repr(C)]
            struct Location {
                resource: *mut c_void,
                kind: u32,
                pad: u32,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            }
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: 16,
                    Height: 16,
                    Depth: 1,
                    RowPitch: 256,
                },
            };
            let src = Location { resource: rt.as_raw(), kind: 0, pad: 0, footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default() };
            let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(raw, "CopyTextureRegion");
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(raw, &dst, 0, 0, 0, &src, std::ptr::null()) };
            transition(l, &rt, 0x800, 0x4);
        });
        // SAFETY: a mapped readback buffer the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back), 4096) };
        assert_eq!(&got[8 * 256 + 8 * 4..][..4], [128, 64, 70, 255], "slot 2's size and stride, and the first instance");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// `SetSamplePositions` keeps the title's positions with the list's state, for every host list
    /// the list is cut into, and zero samples go back to the standard positions.
    #[test]
    fn sample_positions_are_kept_with_the_lists_state() {
        let Some(d) = title_device() else { return };
        super::resources::run(&d, super::resources::DIRECT, |l| {
            let raw = l.as_raw();
            let set: unsafe extern "system" fn(*mut c_void, u32, u32, *const D3D12_SAMPLE_POSITION) = call(raw, "SetSamplePositions");
            use crate::xs::list::List;
            // SAFETY: the test's graphics list.
            let list = unsafe { &*raw.cast::<crate::xs::com::Com<crate::xs::list::GraphicsList>>() };
            let positions = [D3D12_SAMPLE_POSITION { X: -4, Y: 4 }, D3D12_SAMPLE_POSITION { X: 4, Y: -4 }];
            // SAFETY: the method's shape, two samples over one pixel.
            unsafe { set(raw, 2, 1, positions.as_ptr()) };
            let kept = list
                .inner
                .rec()
                .draw_state_now()
                .sample_positions
                .map(|(s, p, v)| (s, p, v.iter().map(|q| (q.X, q.Y)).collect::<Vec<_>>()));
            assert_eq!(kept, Some((2, 1, vec![(-4, 4), (4, -4)])));
            // SAFETY: as above, back to the standard positions.
            unsafe { set(raw, 0, 0, std::ptr::null()) };
            assert!(list.inner.rec().draw_state_now().sample_positions.is_none());
        });
    }

    /// `SetViewInstanceMask` keeps its mask with the list's draw state.
    #[test]
    fn the_view_instance_mask_is_kept_with_the_lists_state() {
        let Some(d) = title_device() else { return };
        super::resources::run(&d, super::resources::DIRECT, |l| {
            let raw = l.as_raw();
            let set: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "SetViewInstanceMask");
            use crate::xs::list::List;
            // SAFETY: the test's graphics list.
            let list = unsafe { &*raw.cast::<crate::xs::com::Com<crate::xs::list::GraphicsList>>() };
            assert_eq!(list.inner.rec().draw_state_now().view_instance_mask, 0);
            // SAFETY: the method's shape.
            unsafe { set(raw, 0b101) };
            assert_eq!(list.inner.rec().draw_state_now().view_instance_mask, 0b101);
        });
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// `RSSetShadingRateImage` sets the console's image on the host where the host reads one with the console's 8 by 8
    /// tile at tier 2, carried with the list's state; elsewhere it is logged once and every pixel shaded. A null image
    /// clears it, and a texture that isn't `R8_UINT` fails by name.
    #[test]
    fn a_shading_rate_image_is_set_where_the_host_reads_the_consoles_tile() {
        use super::resources::{DIRECT, committed, run, target};
        use crate::xs::com::E_NOTIMPL;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UINT;
        const SITE: &str = "ID3D12GraphicsCommandList::RSSetShadingRateImage";
        let Some(d) = title_device() else { return };
        let desc = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8_UINT, Flags: D3D12_RESOURCE_FLAG_NONE, ..target(16) };
        let image = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &desc, 0x100_0000);
        let wrong = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(16), 0);
        let host = super::host_resource(&image);
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a live host resource and an out pointer.
        unsafe { host.GetDevice(&mut device) }.unwrap();
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        // SAFETY: a live device and the feature's own structure.
        unsafe { device.unwrap().CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, (&raw mut o).cast(), size_of_val(&o) as u32) }.unwrap();
        let reads = o.VariableShadingRateTier.0 >= D3D12_VARIABLE_SHADING_RATE_TIER_2.0 && o.ShadingRateImageTileSize == 8;
        println!(
            "host: tier {}, tile {}: the image is {}",
            o.VariableShadingRateTier.0,
            o.ShadingRateImageTileSize,
            if reads { "set" } else { "dropped" }
        );
        let (dropped, refused) = (crate::xs::failures::count_here(SITE, E_NOTIMPL), crate::xs::failures::count_here(SITE, E_INVALIDARG));
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let set: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "RSSetShadingRateImage");
            use crate::xs::list::List;
            // SAFETY: the test's graphics list.
            let list = unsafe { &*raw.cast::<crate::xs::com::Com<crate::xs::list::GraphicsList>>() };
            // SAFETY (all below): the method's shape, on the test's textures.
            unsafe { set(raw, image.as_raw()) };
            assert_eq!(list.inner.rec().shading_image_now().as_ref(), reads.then_some(&host));
            assert_eq!(crate::xs::failures::count_here(SITE, E_NOTIMPL), dropped + u64::from(!reads), "dropped by name");
            unsafe { set(raw, wrong.as_raw()) };
            assert_eq!(crate::xs::failures::count_here(SITE, E_INVALIDARG), refused + 1, "not R8_UINT");
            assert_eq!(list.inner.rec().shading_image_now().as_ref(), reads.then_some(&host), "a refused image changes nothing");
            unsafe { set(raw, std::ptr::null_mut()) };
            assert_eq!(list.inner.rec().shading_image_now(), None);
        });
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// `ClearState` puts the list's state back to its defaults and keeps the work recorded before it: a copy on each
    /// side of it lands. A pointer that isn't one of the Core's pipelines fails by name and clears nothing.
    #[test]
    fn clear_state_resets_the_state_and_keeps_the_work() {
        use super::resources::{DIRECT, buffer, committed, map, run};
        let Some(d) = title_device() else { return };
        let src = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xac3);
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(256), 0x400);
        // SAFETY: a mapped upload buffer of 256 bytes.
        unsafe { std::slice::from_raw_parts_mut(map(&src).cast::<u32>(), 64) }.iter_mut().enumerate().for_each(|(k, w)| *w = k as u32 + 1);
        const SITE: &str = "command list::ClearState";
        let refused = crate::xs::failures::count_here(SITE, E_INVALIDARG);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let clear_state: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "ClearState");
            let stencil: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "OMSetStencilRef");
            let bounds: unsafe extern "system" fn(*mut c_void, f32, f32) = call(raw, "OMSetDepthBounds");
            let copy: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, *mut c_void, u64, u64) = call(raw, "CopyBufferRegion");
            use crate::xs::list::List;
            // SAFETY: the test's graphics list.
            let list = unsafe { &*raw.cast::<crate::xs::com::Com<crate::xs::list::GraphicsList>>() };
            // SAFETY: the methods' shapes, on the test's buffers.
            unsafe {
                stencil(raw, 9);
                bounds(raw, 0.25, 0.5);
                copy(raw, back.as_raw(), 0, src.as_raw(), 0, 128);
                clear_state(raw, src.as_raw());
            }
            let kept = list.inner.rec().draw_state_now();
            assert_eq!((kept.stencil_ref, kept.depth_bounds), (9, Some([0.25, 0.5])), "a resource isn't a pipeline");
            // SAFETY: as above.
            unsafe { clear_state(raw, std::ptr::null_mut()) };
            let cleared = list.inner.rec().draw_state_now();
            assert_eq!((cleared.stencil_ref, cleared.depth_bounds), (0, None), "back to the defaults");
            // SAFETY: as above.
            unsafe { copy(raw, back.as_raw(), 128, src.as_raw(), 128, 128) };
        });
        assert!(crate::xs::failures::count_here(SITE, E_INVALIDARG) > refused, "the resource fails by name");
        // SAFETY: a mapped readback buffer of 256 bytes the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back).cast::<u32>(), 64) };
        assert!(got.iter().enumerate().all(|(k, &w)| w == k as u32 + 1), "both copies landed: {got:?}");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// The PC's `OMSetDepthBounds` sets the same range as the console's `OMSetDepthBoundsX`, and
    /// `OMSetFrontAndBackStencilRef` keeps the back faces' reference apart only while it differs
    /// from the front's; a later `OMSetStencilRef` sets both again.
    #[test]
    fn the_pcs_depth_bounds_and_front_and_back_stencil_refs_set_the_draw_state() {
        let Some(d) = title_device() else { return };
        super::resources::run(&d, super::resources::DIRECT, |l| {
            let raw = l.as_raw();
            let bounds: unsafe extern "system" fn(*mut c_void, f32, f32) = call(raw, "OMSetDepthBounds");
            let both: unsafe extern "system" fn(*mut c_void, u32, u32) = call(raw, "OMSetFrontAndBackStencilRef");
            let one: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "OMSetStencilRef");
            use crate::xs::list::List;
            // SAFETY: the test's graphics list.
            let list = unsafe { &*raw.cast::<crate::xs::com::Com<crate::xs::list::GraphicsList>>() };
            // SAFETY: the methods' shapes.
            unsafe {
                bounds(raw, 0.125, 0.875);
                both(raw, 3, 5);
            }
            let state = list.inner.rec().draw_state_now();
            assert_eq!(state.depth_bounds, Some([0.125, 0.875]));
            assert_eq!((state.stencil_ref, state.stencil_back), (3, Some(5)));
            // SAFETY: as above.
            unsafe { one(raw, 7) };
            let state = list.inner.rec().draw_state_now();
            assert_eq!((state.stencil_ref, state.stencil_back), (7, None), "one reference for both faces again");
        });
    }

    /// A title's command signature of type `kind` alone, `stride` bytes per command.
    pub(super) fn command_signature(d: &Unknown, arguments: &[[u32; 4]], stride: u32) -> Unknown {
        type F = unsafe extern "system" fn(*mut c_void, *const c_void, *mut c_void, *const Guid, *mut *mut c_void) -> Hresult;
        let f: F = call(d.as_raw(), "CreateCommandSignature");
        let desc = crate::xs::pageables::CommandSignatureDesc {
            stride,
            count: arguments.len() as u32,
            arguments: arguments.as_ptr(),
            node_mask: 0,
        };
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateCommandSignature's shape.
        take(
            unsafe { f(d.as_raw(), (&raw const desc).cast(), std::ptr::null_mut(), &crate::xs::abi::IID_COMMAND_SIGNATURE, &mut out) },
            out,
        )
    }

    /// `ExecuteIndirect` of a draw signature draws as `DrawInstanced` would, its arguments read from a title buffer by
    /// the GPU, with the list's state and each stage's `b0`; a signature that also sets root constants is dropped by
    /// name.
    #[test]
    fn an_indirect_draw_reads_its_arguments_from_title_memory() {
        use super::compute::signature;
        use super::resources::{DIRECT, buffer, committed, map, rtv_heap, run, target, transition};
        use crate::xs::com::{ComPtr, E_NOTIMPL};
        use crate::xs::device::Device;
        use crate::xs::failures::count_here as count;
        use crate::xs::pipeline::PipelineState;
        use xsemu_shader::container::native::{RootParam, RootType};

        let Some(d) = title_device() else { return };
        if let Some(lacks) = super::compute::host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        // SAFETY: the title's device is ours.
        let device = unsafe { ComPtr::<Device>::from_title(d.as_raw()) }.unwrap();
        let (vs, ps) = (crate::shader::compile(VS, "main", "vs_5_1").unwrap(), crate::shader::compile(PS, "main", "ps_5_1").unwrap());
        let host = host_graphics(&device.inner, &stream(&title_stream()).unwrap(), &[(Stage::Vertex, &vs), (Stage::Pixel, &ps)]).unwrap();
        let constants =
            |slot| vec![RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot }];
        let pso: Unknown =
            ComPtr::new(PipelineState::graphics_for_tests(device, host, vec![(Stage::Vertex, constants(0)), (Stage::Pixel, constants(1))]))
                .into();

        let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(16), 0x4);
        let (_rtvs, rtv) = rtv_heap(&d);
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: the method's shape.
        unsafe { make_rtv(d.as_raw(), rt.as_raw(), std::ptr::null(), rtv) };
        let arguments = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3);
        // SAFETY: a mapped upload buffer of 256 bytes: two commands' draw arguments, the second never run.
        unsafe { std::ptr::copy_nonoverlapping([3u32, 1, 0, 0, 3, 1, 0, 0].as_ptr(), map(&arguments).cast(), 8) };
        let back = committed(&d, D3D12_HEAP_TYPE_READBACK, &buffer(4096), 0x400);
        let root = signature(&d);
        let draws = command_signature(&d, &[[0, 0, 0, 0]], 16);
        let constants_and_draw = command_signature(&d, &[[5, 1, 0, 4], [0, 0, 0, 0]], 32);
        const SITE: &str = "command list::ExecuteIndirect";
        let refused = count(SITE, E_NOTIMPL);
        let f = |v: [f32; 4]| v.map(f32::to_bits);
        run(&d, DIRECT, |l| {
            let raw = l.as_raw();
            let clear: unsafe extern "system" fn(*mut c_void, u64, *const [f32; 4], u32, *const c_void) =
                call(raw, "ClearRenderTargetView");
            let targets: unsafe extern "system" fn(*mut c_void, u32, *const u64, i32, *const u64) = call(raw, "OMSetRenderTargets");
            let viewports: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_VIEWPORT) = call(raw, "RSSetViewports");
            let scissors: unsafe extern "system" fn(*mut c_void, u32, *const windows::Win32::Foundation::RECT) =
                call(raw, "RSSetScissorRects");
            let topology: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "IASetPrimitiveTopology");
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetGraphicsRootSignature");
            let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                call(raw, "SetGraphicsRoot32BitConstants");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let indirect: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64) =
                call(raw, "ExecuteIndirect");
            // SAFETY: the methods' shapes, with the test's objects.
            unsafe {
                clear(raw, rtv, &[0.0, 0.0, 1.0, 1.0], 0, std::ptr::null());
                targets(raw, 1, &rtv, 0, std::ptr::null());
                viewports(raw, 1, &D3D12_VIEWPORT { Width: 16.0, Height: 16.0, MaxDepth: 1.0, ..Default::default() });
                scissors(raw, 1, &windows::Win32::Foundation::RECT { right: 16, bottom: 16, ..Default::default() });
                topology(raw, 4);
                set_signature(raw, root.as_raw());
                set_pipeline(raw, pso.as_raw());
                set_constants(raw, 0, 4, f([1.0, 0.0, 0.0, 0.0]).as_ptr(), 0);
                set_constants(raw, 1, 4, f([1.0, 0.0, 0.0, 1.0]).as_ptr(), 0);
                indirect(raw, draws.as_raw(), 1, arguments.as_raw(), 0, std::ptr::null_mut(), 0);
                set_constants(raw, 0, 4, f([-2.0, 0.0, 0.0, 0.0]).as_ptr(), 0);
                set_constants(raw, 1, 4, f([0.0, 1.0, 0.0, 1.0]).as_ptr(), 0);
                indirect(raw, constants_and_draw.as_raw(), 1, arguments.as_raw(), 0, std::ptr::null_mut(), 0);
            }
            transition(l, &rt, 0x4, 0x800);
            #[repr(C)]
            struct Location {
                resource: *mut c_void,
                kind: u32,
                pad: u32,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            }
            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: 16,
                    Height: 16,
                    Depth: 1,
                    RowPitch: 256,
                },
            };
            let src = Location { resource: rt.as_raw(), kind: 0, pad: 0, footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default() };
            let dst = Location { resource: back.as_raw(), kind: 1, pad: 0, footprint };
            let copy: unsafe extern "system" fn(*mut c_void, *const Location, u32, u32, u32, *const Location, *const c_void) =
                call(raw, "CopyTextureRegion");
            // SAFETY: CopyTextureRegion's shape.
            unsafe { copy(raw, &dst, 0, 0, 0, &src, std::ptr::null()) };
            transition(l, &rt, 0x800, 0x4);
        });
        assert!(count(SITE, E_NOTIMPL) > refused, "a signature with root constants is dropped by name");
        // SAFETY: a mapped readback buffer the GPU is done with.
        let got = unsafe { std::slice::from_raw_parts(map(&back), 4096) };
        let pixel = |x: usize, y: usize| &got[y * 256 + x * 4..][..4];
        assert_eq!(pixel(12, 8), [255, 0, 0, 255], "the indirect draw, moved right by the vertex stage's b0, red");
        assert_eq!(pixel(3, 8), [0, 0, 255, 255], "the dropped one drew nothing");
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// The indirect guard checks draw records too: records of all-ones instances (one of them of no vertices) and one past the most vertices run empty
    /// and are logged, the title's own arguments stay as it wrote them, and a sane record beside them still draws.
    #[test]
    fn the_indirect_guard_runs_runaway_draw_records_empty_and_logs_them() {
        use super::compute::signature;
        use super::resources::{DIRECT, buffer, committed, map, rtv_heap, target};
        use crate::xs::clamp::VERTICES;
        use crate::xs::com::ComPtr;
        use crate::xs::device::Device;
        use crate::xs::pipeline::PipelineState;
        use xsemu_shader::container::native::{RootParam, RootType};

        let Some(d) = title_device() else { return };
        if let Some(lacks) = super::compute::host_lacks() {
            super::skip(&format!("the host can't run translated programs ({lacks})"));
            return;
        }
        // SAFETY: the title's device is ours.
        let device = unsafe { ComPtr::<Device>::from_title(d.as_raw()) }.unwrap();
        let (vs, ps) = (crate::shader::compile(VS, "main", "vs_5_1").unwrap(), crate::shader::compile(PS, "main", "ps_5_1").unwrap());
        let host = host_graphics(&device.inner, &stream(&title_stream()).unwrap(), &[(Stage::Vertex, &vs), (Stage::Pixel, &ps)]).unwrap();
        let constants =
            |slot| vec![RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot }];
        let pso: Unknown =
            ComPtr::new(PipelineState::graphics_for_tests(device, host, vec![(Stage::Vertex, constants(0)), (Stage::Pixel, constants(1))]))
                .into();
        let rt = committed(&d, D3D12_HEAP_TYPE_DEFAULT, &target(16), 0x4);
        let (_rtvs, rtv) = rtv_heap(&d);
        let make_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64) = call(d.as_raw(), "CreateRenderTargetView");
        // SAFETY: the method's shape.
        unsafe { make_rtv(d.as_raw(), rt.as_raw(), std::ptr::null(), rtv) };
        let arguments = committed(&d, D3D12_HEAP_TYPE_UPLOAD, &buffer(256), 0xAC3);
        let records: [u32; 16] = [3, u32::MAX, 0, 0, VERTICES / 128 + 1, 128, 0, 0, 0, u32::MAX, 0, 0, 3, 1, 0, 0];
        // SAFETY: a mapped upload buffer of 256 bytes: four draw records 16 bytes apart.
        unsafe { std::ptr::copy_nonoverlapping(records.as_ptr(), map(&arguments).cast(), 16) };
        let root = signature(&d);
        let draws = command_signature(&d, &[[0, 0, 0, 0]], 16);
        let before = crate::xs::clamp::counts();
        let f = |v: [f32; 4]| v.map(f32::to_bits);
        let (q, a, fence) = (super::queue(&d, DIRECT), super::allocator(&d, DIRECT), super::fence(&d));
        let l = super::list(&d, DIRECT, &a);
        {
            let raw = l.as_raw();
            let targets: unsafe extern "system" fn(*mut c_void, u32, *const u64, i32, *const u64) = call(raw, "OMSetRenderTargets");
            let viewports: unsafe extern "system" fn(*mut c_void, u32, *const D3D12_VIEWPORT) = call(raw, "RSSetViewports");
            let scissors: unsafe extern "system" fn(*mut c_void, u32, *const windows::Win32::Foundation::RECT) =
                call(raw, "RSSetScissorRects");
            let topology: unsafe extern "system" fn(*mut c_void, u32) = call(raw, "IASetPrimitiveTopology");
            let set_signature: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetGraphicsRootSignature");
            let set_constants: unsafe extern "system" fn(*mut c_void, u32, u32, *const u32, u32) =
                call(raw, "SetGraphicsRoot32BitConstants");
            let set_pipeline: unsafe extern "system" fn(*mut c_void, *mut c_void) = call(raw, "SetPipelineState");
            let indirect: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void, u64, *mut c_void, u64) =
                call(raw, "ExecuteIndirect");
            // SAFETY: the methods' shapes, with the test's objects.
            unsafe {
                targets(raw, 1, &rtv, 0, std::ptr::null());
                viewports(raw, 1, &D3D12_VIEWPORT { Width: 16.0, Height: 16.0, MaxDepth: 1.0, ..Default::default() });
                scissors(raw, 1, &windows::Win32::Foundation::RECT { right: 16, bottom: 16, ..Default::default() });
                topology(raw, 4);
                set_signature(raw, root.as_raw());
                set_pipeline(raw, pso.as_raw());
                set_constants(raw, 0, 4, f([1.0, 0.0, 0.0, 0.0]).as_ptr(), 0);
                set_constants(raw, 1, 4, f([1.0, 0.0, 0.0, 1.0]).as_ptr(), 0);
                indirect(raw, draws.as_raw(), 4, arguments.as_raw(), 0, std::ptr::null_mut(), 0);
            }
        }
        assert_eq!(close(&l), S_OK);
        super::execute(&q, &[&l]);
        super::signal(&q, &fence, 1);
        super::wait_cpu(&fence, 1);
        let reset: unsafe extern "system" fn(*mut c_void) -> i32 = call(a.as_raw(), "Reset");
        // SAFETY: the method's shape; the GPU is done with the allocator's list.
        assert_eq!(unsafe { reset(a.as_raw()) }, S_OK);
        let after = crate::xs::clamp::counts();
        assert!(after[0] > before[0] && after[4] > before[4], "logged {before:?} before, {after:?} after");
        // SAFETY: a mapped upload buffer the GPU is done with.
        let kept = unsafe { std::slice::from_raw_parts(map(&arguments).cast::<u32>(), 16) };
        assert_eq!(kept, &records[..], "the guard changes its own copy, never the title's arguments");
        crate::xs::entry::tests::assert_no_debug_errors();
    }
}

/// `COVERAGE.md`'s table is the tables the Core hands out: per interface, the slots a method of
/// the Core's answers and the slots that hold their named trap.
#[cfg(test)]
mod page_pools {
    use std::sync::Mutex;

    use windows::Win32::Graphics::Direct3D12::ID3D12Fence;
    use xsemu_memory::pages::RemapError;

    use super::*;
    use crate::xs::com::{E_FAIL, E_NOTIMPL, downcast};
    use crate::xs::device::Device;
    use crate::xs::fence::Fence;
    use crate::xs::pages::{Batch, PAGE, Range, Remap, Source};

    const POOL: u64 = 0x7_0000_0000;
    const AT: u64 = 0x7_8000_0000;

    struct Gate(ID3D12Fence);

    // SAFETY: a host fence is free-threaded.
    unsafe impl Send for Gate {}

    /// The fence whose progress each recorded batch notes, and the batches.
    static FENCE: Mutex<Option<Gate>> = Mutex::new(None);
    static SEEN: Mutex<Vec<(Vec<Remap>, u64)>> = Mutex::new(Vec::new());

    /// Records each batch with how far [`FENCE`] had got when it ran.
    fn record(batch: &[Remap]) -> Result<(), RemapError> {
        // SAFETY: a valid fence.
        let reached = FENCE.lock().unwrap().as_ref().map_or(0, |g| unsafe { g.0.GetCompletedValue() });
        SEEN.lock().unwrap().push((batch.to_vec(), reached));
        Ok(())
    }

    fn refuse(batch: &[Remap]) -> Result<(), RemapError> {
        Err(RemapError::NotMappable { at: batch[0].at })
    }

    fn device(d: &Unknown) -> &Device {
        // SAFETY: a live device of ours.
        &unsafe { downcast::<Device>(d.as_raw()) }.unwrap().inner
    }

    #[test]
    fn a_pools_handle_is_its_base_and_unregisters_once() {
        let Some(d) = title_device() else { return };
        let register: unsafe extern "system" fn(*mut c_void, u64, u32, *mut u64) -> Hresult = call(d.as_raw(), "RegisterPagePoolX");
        let register2: unsafe extern "system" fn(*mut c_void, u64, u32, u32, *mut u64) -> Hresult = call(d.as_raw(), "RegisterPagePool2X");
        let unregister: unsafe extern "system" fn(*mut c_void, u64) -> Hresult = call(d.as_raw(), "UnregisterPagePoolX");
        let mut handle = 0u64;
        // SAFETY (all below): the methods' shapes.
        unsafe {
            assert_eq!(register(d.as_raw(), POOL + 0x1000, 4, &mut handle), E_INVALIDARG);
            assert_eq!(register(d.as_raw(), POOL, 0, &mut handle), E_INVALIDARG);
            assert_eq!(register(d.as_raw(), POOL, 4, std::ptr::null_mut()), E_INVALIDARG);
            assert_eq!(register(d.as_raw(), POOL, 4, &mut handle), S_OK);
            assert_eq!(handle, POOL);
            assert_eq!(register2(d.as_raw(), POOL + 16 * PAGE, 4, 1, &mut handle), S_OK);
            assert_eq!(handle, POOL + 16 * PAGE);
            device(&d).fills.keep_pool(POOL, 4);
            device(&d).fills.keep_pool(POOL + 16 * PAGE, 4);
            assert_eq!(unregister(d.as_raw(), POOL), S_OK);
            assert_eq!(device(&d).fills.pools_kept(), [POOL + 16 * PAGE], "the GPU untile's windows over a pool go with it");
            assert_eq!(unregister(d.as_raw(), POOL), E_INVALIDARG);
            assert_eq!(register(d.as_raw(), POOL + 16 * PAGE, 8, &mut handle), S_OK);
            assert!(device(&d).fills.pools_kept().is_empty(), "and with a pool registered again over it");
            assert_eq!(unregister(d.as_raw(), POOL + 16 * PAGE), S_OK);
        }
    }

    #[test]
    fn a_remap_runs_after_the_queues_work_before_it() {
        let Some(d) = super::super::entry::tests::private_device() else { return };
        let (q, done, gate) = (queue(&d, 0), fence(&d), fence(&d));
        type Batched = unsafe extern "system" fn(*mut c_void, u32, *const Batch, u64, u32, u32) -> Hresult;
        type Copy = unsafe extern "system" fn(*mut c_void, u64, u32, *const Range, u64, u32, u32) -> Hresult;
        type Clear = unsafe extern "system" fn(*mut c_void, u64, u32, u32) -> Hresult;
        let (batched, copy, clear): (Batched, Copy, Clear) =
            (call(q.as_raw(), "CopyPageMappingsBatchX"), call(q.as_raw(), "CopyPageMappingsX"), call(q.as_raw(), "ClearPageMappingsX"));
        let ranges = [Range { kind: 0, start: 2, count: 2 }, Range { kind: 3, start: 0, count: 1 }, Range { kind: 1, start: 0, count: 2 }];
        let batches = [Batch { at: AT, count: 3, _reserved: 0, ranges: ranges.as_ptr() }];
        // SAFETY: the method's shape.
        assert_eq!(unsafe { batched(q.as_raw(), 1, batches.as_ptr(), POOL, 4, 0) }, E_NOTIMPL, "no title, so no physical pages to remap");

        // SAFETY: a live fence of ours.
        let host = unsafe { downcast::<Fence>(done.as_raw()) }.unwrap().inner.host.clone();
        *FENCE.lock().unwrap() = Some(Gate(host));
        *device(&d).remap.lock().unwrap() = record;
        let w: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> Hresult = call(q.as_raw(), "Wait");
        // SAFETY: Wait's shape.
        assert_eq!(unsafe { w(q.as_raw(), gate.as_raw(), 1) }, S_OK);
        signal(&q, &done, 5);
        let raw = gate.as_raw() as usize;
        let open = xsemu_telemetry::thread::spawn("test.gate", xsemu_telemetry::thread::Role::Title, move || {
            std::thread::sleep(Duration::from_millis(300));
            let s: unsafe extern "system" fn(*mut c_void, u64) -> Hresult = call(raw as *mut c_void, "Signal");
            // SAFETY: the fence's CPU Signal; the test holds the fence until this thread is joined.
            unsafe { s(raw as *mut c_void, 1) }
        })
        .unwrap();
        // SAFETY: the method's shape.
        assert_eq!(unsafe { batched(q.as_raw(), 1, batches.as_ptr(), POOL, 4, 0) }, S_OK);
        assert_eq!(open.join().unwrap(), S_OK);
        // SAFETY: as above.
        unsafe {
            assert_eq!(copy(q.as_raw(), AT + 8 * PAGE, 1, ranges.as_ptr(), POOL, 4, 0), S_OK);
            assert_eq!(clear(q.as_raw(), AT, 3, 0), S_OK);
            assert_eq!(copy(q.as_raw(), AT, 1, [Range { kind: 0, start: 3, count: 2 }].as_ptr(), POOL, 4, 0), E_INVALIDARG);
            assert_eq!(clear(q.as_raw(), AT, 0, 0), S_OK, "nothing to remap");
        }
        let seen = SEEN.lock().unwrap().clone();
        assert_eq!(
            seen,
            [
                (
                    vec![
                        Remap { at: AT, pages: 2, from: Source::Run(POOL + 2 * PAGE) },
                        Remap { at: AT + 3 * PAGE, pages: 2, from: Source::Repeat(POOL) },
                    ],
                    5
                ),
                (vec![Remap { at: AT + 8 * PAGE, pages: 2, from: Source::Run(POOL + 2 * PAGE) }], 5),
                (vec![Remap { at: AT, pages: 3, from: Source::Nothing }], 5),
            ]
        );

        *device(&d).remap.lock().unwrap() = refuse;
        // SAFETY: as above.
        assert_eq!(unsafe { clear(q.as_raw(), AT, 1, 0) }, E_FAIL);
        *device(&d).remap.lock().unwrap() = xsemu_memory::pages::remap;
    }

    static TILES_SEEN: Mutex<Vec<Remap>> = Mutex::new(Vec::new());

    fn record_tiles(batch: &[Remap]) -> Result<(), RemapError> {
        TILES_SEEN.lock().unwrap().extend_from_slice(batch);
        Ok(())
    }

    /// A reserved buffer has address space of its own, and the queue's tile mappings become page remaps into it: heap
    /// tiles in a run, a repeated tile, no tile, skipped tiles, and another reserved buffer's tiles; a texture's tiles
    /// are the pages its console layout keeps them in, its packed mips one tile, and one with no such layout fails.
    #[test]
    fn tile_mappings_remap_a_reserved_resources_pages() {
        use windows::Win32::Graphics::Direct3D12::*;
        let Some(d) = super::super::entry::tests::private_device() else { return };
        type Reserved = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const crate::xs::abi::Guid,
            *mut *mut c_void,
        ) -> Hresult;
        let make: Reserved = call(d.as_raw(), "CreateReservedResource");
        let reserved = |desc: D3D12_RESOURCE_DESC| {
            let mut out = std::ptr::null_mut();
            // SAFETY: CreateReservedResource's shape.
            take(unsafe { make(d.as_raw(), &desc, 0, std::ptr::null(), &crate::xs::abi::IID_RESOURCE, &mut out) }, out)
        };
        let buffer = |tiles: u64| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: tiles * PAGE,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let (a, b) = (reserved(buffer(8)), reserved(buffer(4)));
        let res = |u: &Unknown| &unsafe { downcast::<crate::xs::resource::Resource>(u.as_raw()) }.unwrap().inner;
        let (at_a, at_b) = (res(&a).address, res(&b).address);
        assert!(at_a.is_multiple_of(PAGE) && res(&a).reserved_bytes() == Some(8 * PAGE), "its own pages");
        assert!(at_b >= at_a + 8 * PAGE || at_b + 4 * PAGE <= at_a, "apart from the other's");

        type Heap3 = unsafe extern "system" fn(*mut c_void, *const c_void, *const crate::xs::abi::Guid, *mut *mut c_void) -> Hresult;
        let heap_desc = D3D12_HEAP_DESC {
            SizeInBytes: 8 * PAGE,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            ..Default::default()
        };
        let create_heap: Heap3 = call(d.as_raw(), "CreateHeap");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateHeap's shape.
        let heap = take(unsafe { create_heap(d.as_raw(), (&raw const heap_desc).cast(), &crate::xs::abi::IID_HEAP, &mut out) }, out);
        // SAFETY: a live heap of ours.
        let h = unsafe { downcast::<crate::xs::pageables::Heap>(heap.as_raw()) }.unwrap().inner.address(0, 1).unwrap();

        let q = queue(&d, 0);
        type Update = unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            u32,
            *const D3D12_TILED_RESOURCE_COORDINATE,
            *const D3D12_TILE_REGION_SIZE,
            *mut c_void,
            u32,
            *const u32,
            *const u32,
            *const u32,
            u32,
        ) -> Hresult;
        type CopyTiles = unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const D3D12_TILED_RESOURCE_COORDINATE,
            *mut c_void,
            *const D3D12_TILED_RESOURCE_COORDINATE,
            *const D3D12_TILE_REGION_SIZE,
            u32,
        ) -> Hresult;
        let (update, copy): (Update, CopyTiles) = (call(q.as_raw(), "UpdateTileMappings"), call(q.as_raw(), "CopyTileMappings"));
        *device(&d).remap.lock().unwrap() = record_tiles;
        TILES_SEEN.lock().unwrap().clear();
        let coord = |x| D3D12_TILED_RESOURCE_COORDINATE { X: x, Y: 0, Z: 0, Subresource: 0 };
        let size = |n| D3D12_TILE_REGION_SIZE { NumTiles: n, ..Default::default() };
        // Tiles 1..8 of a: 2 from heap tile 3, 1 skipped, 2 of heap tile 5 repeated, 2 with no tile.
        let (starts, sizes) = ([coord(1)], [size(7)]);
        let (flags, offsets, counts) = ([0u32, 2, 4, 1], [3u32, 0, 5, 0], [2u32, 1, 2, 2]);
        // SAFETY (all below): the methods' shapes, on the test's objects.
        unsafe {
            let hr = update(
                q.as_raw(),
                a.as_raw(),
                1,
                starts.as_ptr(),
                sizes.as_ptr(),
                heap.as_raw(),
                4,
                flags.as_ptr(),
                offsets.as_ptr(),
                counts.as_ptr(),
                0,
            );
            assert_eq!(hr, S_OK);
            assert_eq!(copy(q.as_raw(), b.as_raw(), &coord(0), a.as_raw(), &coord(1), &size(2), 0), S_OK);
            assert_eq!(copy(q.as_raw(), b.as_raw(), &coord(3), a.as_raw(), &coord(0), &size(2), 0), E_INVALIDARG, "past b's end");
            let past = [size(8)];
            let hr = update(
                q.as_raw(),
                a.as_raw(),
                1,
                starts.as_ptr(),
                past.as_ptr(),
                heap.as_raw(),
                1,
                std::ptr::null(),
                offsets.as_ptr(),
                std::ptr::null(),
                0,
            );
            assert_eq!(hr, E_INVALIDARG, "a region past a's tiles");
        }
        assert_eq!(
            *TILES_SEEN.lock().unwrap(),
            [
                Remap { at: at_a + PAGE, pages: 2, from: Source::Run(h + 3 * PAGE) },
                Remap { at: at_a + 4 * PAGE, pages: 2, from: Source::Repeat(h + 5 * PAGE) },
                Remap { at: at_a + 6 * PAGE, pages: 2, from: Source::Nothing },
                Remap { at: at_b, pages: 2, from: Source::Run(at_a + PAGE) },
            ]
        );

        // A texture's tiles are the pages its console layout keeps them in: the console's 64 KiB display swizzle
        // (XG layout 266), 512 by 512 at four bytes, 10 mips: 4 by 4 tiles, then 2 by 2, then 1, then the packed mips.
        let texture_desc = |layout: i32| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 512,
            Height: 512,
            DepthOrArraySize: 1,
            MipLevels: 10,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT(layout),
            ..Default::default()
        };
        let texture = reserved(texture_desc(266));
        let at_t = res(&texture).address;
        let tiling = crate::formats::xg_layout::Tiling::new(
            crate::xs::states::texture_surface(crate::xs::resource::console_desc(&texture_desc(266))).unwrap(),
        )
        .unwrap();
        assert_eq!((tiling.tiles(), tiling.standard_mips()), (22, 3));
        let tile = |x, y, subresource| {
            let at = crate::formats::xg_layout::TileAt { x, y, z: 0, subresource };
            at_t + tiling.page(tiling.index(at).unwrap()).unwrap()
        };
        let pages = |remaps: &[Remap]| {
            let step = |from: Source, k: u64| match from {
                Source::Run(a) => Source::Run(a + k * PAGE),
                other => other,
            };
            remaps.iter().flat_map(|r| (0..r.pages).map(move |k| (r.at + k * PAGE, step(r.from, k)))).collect::<Vec<_>>()
        };
        TILES_SEEN.lock().unwrap().clear();
        let at = |x, y, subresource| D3D12_TILED_RESOURCE_COORDINATE { X: x, Y: y, Z: 0, Subresource: subresource };
        let boxed = D3D12_TILE_REGION_SIZE { NumTiles: 4, UseBox: true.into(), Width: 2, Height: 2, Depth: 1 };
        // A 2 by 2 box at (1, 1) of mip 0 from heap tiles 0..4, mip 1's last tile and the packed mips (named
        // through the last mip) from heap tile 6, by the resource's tile order.
        let (starts, sizes) = ([at(1, 1, 0), at(1, 1, 1), at(0, 0, 9)], [boxed, size(1), size(1)]);
        let (offsets, counts) = ([0u32, 6], [4u32, 2]);
        // SAFETY (all below): the methods' shapes, on the test's objects.
        unsafe {
            let hr = update(
                q.as_raw(),
                texture.as_raw(),
                3,
                starts.as_ptr(),
                sizes.as_ptr(),
                heap.as_raw(),
                2,
                std::ptr::null(),
                offsets.as_ptr(),
                counts.as_ptr(),
                0,
            );
            assert_eq!(hr, S_OK);
            assert_eq!(copy(q.as_raw(), texture.as_raw(), &at(0, 0, 2), texture.as_raw(), &at(2, 2, 0), &size(1), 0), S_OK);
            let outside = update(
                q.as_raw(),
                texture.as_raw(),
                1,
                [at(2, 0, 1)].as_ptr(),
                [size(1)].as_ptr(),
                heap.as_raw(),
                1,
                std::ptr::null(),
                offsets.as_ptr(),
                std::ptr::null(),
                0,
            );
            assert_eq!(outside, E_INVALIDARG, "mip 1 is 2 tiles across");
        }
        let seen = pages(&TILES_SEEN.lock().unwrap());
        assert_eq!(
            seen,
            [
                (tile(1, 1, 0), Source::Run(h)),
                (tile(2, 1, 0), Source::Run(h + PAGE)),
                (tile(1, 2, 0), Source::Run(h + 2 * PAGE)),
                (tile(2, 2, 0), Source::Run(h + 3 * PAGE)),
                (tile(1, 1, 1), Source::Run(h + 6 * PAGE)),
                (tile(0, 0, 3), Source::Run(h + 7 * PAGE)),
                (tile(0, 0, 2), Source::Run(tile(2, 2, 0))),
            ]
        );
        let pages_of_t: std::collections::BTreeSet<u64> = seen.iter().map(|(at, _)| *at).collect();
        assert_eq!(pages_of_t.len(), 7, "each tile its own page");
        assert!(
            pages_of_t.iter().all(|&p| p.is_multiple_of(PAGE) && p >= at_t && p + PAGE <= at_t + res(&texture).reserved_bytes().unwrap())
        );

        // A texture with no console layout in 64 KiB blocks (the PC's 64 KiB undefined swizzle) is refused by name.
        let pc = reserved(texture_desc(D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE.0));
        // SAFETY: as above.
        let hr = unsafe {
            update(
                q.as_raw(),
                pc.as_raw(),
                1,
                [at(0, 0, 0)].as_ptr(),
                [size(1)].as_ptr(),
                heap.as_raw(),
                1,
                std::ptr::null(),
                offsets.as_ptr(),
                std::ptr::null(),
                0,
            )
        };
        assert_eq!(hr, E_NOTIMPL, "no console tile layout");
        *device(&d).remap.lock().unwrap() = xsemu_memory::pages::remap;
    }

    /// `CopyTiles` on both list kinds: a reserved buffer's tiles are its own bytes, so a copy of unmapped tiles fails by
    /// name and records nothing, as do a texture's tiles, a direction that isn't exactly one, and a region past the
    /// linear buffer.
    #[test]
    fn copy_tiles_names_what_it_cannot_copy() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        const SITE: &str = "ID3D12GraphicsCommandList::CopyTiles";
        let Some(d) = super::super::entry::tests::private_device() else { return };
        type Reserved = unsafe extern "system" fn(
            *mut c_void,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const crate::xs::abi::Guid,
            *mut *mut c_void,
        ) -> Hresult;
        let make: Reserved = call(d.as_raw(), "CreateReservedResource");
        let reserved = |desc: D3D12_RESOURCE_DESC| {
            let mut out = std::ptr::null_mut();
            // SAFETY: CreateReservedResource's shape.
            take(unsafe { make(d.as_raw(), &desc, 0, std::ptr::null(), &crate::xs::abi::IID_RESOURCE, &mut out) }, out)
        };
        let tiled = reserved(resources::buffer(4 * PAGE));
        let texture = reserved(D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT(266),
            ..Default::default()
        });
        let linear = resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &resources::buffer(2 * PAGE), 0);
        type CopyTiles = unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const D3D12_TILED_RESOURCE_COORDINATE,
            *const D3D12_TILE_REGION_SIZE,
            *mut c_void,
            u64,
            u32,
        );
        let start = D3D12_TILED_RESOURCE_COORDINATE { X: 1, ..Default::default() };
        let two = D3D12_TILE_REGION_SIZE { NumTiles: 2, ..Default::default() };
        for kind in [0u32, 16] {
            let a = super::allocator(&d, kind);
            let l = super::list(&d, kind, &a);
            let copy: CopyTiles = call(l.as_raw(), "CopyTiles");
            let count = |hr| crate::xs::failures::count_here(SITE, hr);
            let (notimpl, invalid) = (count(E_NOTIMPL), count(E_INVALIDARG));
            // SAFETY (all below): CopyTiles' shape, on the test's objects.
            unsafe {
                copy(l.as_raw(), tiled.as_raw(), &start, &two, linear.as_raw(), 0, 1);
                assert_eq!(count(E_NOTIMPL), notimpl + 1, "list {kind}: tiles with no page mapped");
                copy(l.as_raw(), texture.as_raw(), &Default::default(), &two, linear.as_raw(), 0, 2);
                assert_eq!(count(E_NOTIMPL), notimpl + 2, "list {kind}: a texture's tiles");
                copy(l.as_raw(), tiled.as_raw(), &start, &two, linear.as_raw(), 0, 3);
                copy(l.as_raw(), tiled.as_raw(), &start, &two, linear.as_raw(), 0, 4);
                assert_eq!(count(E_INVALIDARG), invalid + 2, "list {kind}: both directions, then neither");
                copy(l.as_raw(), tiled.as_raw(), &start, &two, linear.as_raw(), PAGE, 2);
                copy(
                    l.as_raw(),
                    tiled.as_raw(),
                    &start,
                    &D3D12_TILE_REGION_SIZE { NumTiles: 4, ..Default::default() },
                    linear.as_raw(),
                    0,
                    2,
                );
                assert_eq!(count(E_INVALIDARG), invalid + 4, "list {kind}: past the linear buffer, then past the tiles");
            }
            let close: unsafe extern "system" fn(*mut c_void) -> Hresult = call(l.as_raw(), "Close");
            // SAFETY: Close's shape.
            assert_eq!(unsafe { close(l.as_raw()) }, S_OK);
        }
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Under `gpu.queued_remaps` a remap returns once queued, so the title can open a wait before it from the CPU after
    /// the call, and it is applied before the queue's next signal.
    #[test]
    fn a_queued_remap_returns_at_once_and_is_applied_before_the_next_signal() {
        let Some(d) = super::super::entry::tests::private_device() else { return };
        let (q, done, gate) = (queue(&d, 0), fence(&d), fence(&d));
        type Copy = unsafe extern "system" fn(*mut c_void, u64, u32, *const Range, u64, u32, u32) -> Hresult;
        let copy: Copy = call(q.as_raw(), "CopyPageMappingsX");
        // SAFETY: a live fence of ours.
        let host = unsafe { downcast::<Fence>(done.as_raw()) }.unwrap().inner.host.clone();
        device(&d).queued_remaps.store(true, std::sync::atomic::Ordering::Relaxed);
        *device(&d).remap.lock().unwrap() = record_queued;
        let w: unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> Hresult = call(q.as_raw(), "Wait");
        let open: unsafe extern "system" fn(*mut c_void, u64) -> Hresult = call(gate.as_raw(), "Signal");
        let ranges = [Range { kind: 0, start: 1, count: 2 }];
        let started = std::time::Instant::now();
        // SAFETY (all below): the methods' shapes; the fences are live.
        unsafe {
            assert_eq!(w(q.as_raw(), gate.as_raw(), 1), S_OK);
            assert_eq!(copy(q.as_raw(), AT, 1, ranges.as_ptr(), POOL, 4, 0), S_OK);
            assert!(started.elapsed() < Duration::from_secs(2), "the remap waited for the queue");
            assert!(QUEUED_SEEN.lock().unwrap().is_empty(), "applied before the queue's wait before it was met");
            assert_eq!(open(gate.as_raw(), 1), S_OK);
        }
        signal(&q, &done, 7);
        let end = std::time::Instant::now() + Duration::from_secs(10);
        // SAFETY: a valid fence.
        while unsafe { host.GetCompletedValue() } < 7 {
            assert!(std::time::Instant::now() < end, "the queue's signal after the remap never came");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*QUEUED_SEEN.lock().unwrap(), [Remap { at: AT, pages: 2, from: Source::Run(POOL + PAGE) }]);
        *device(&d).remap.lock().unwrap() = xsemu_memory::pages::remap;
    }

    static QUEUED_SEEN: Mutex<Vec<Remap>> = Mutex::new(Vec::new());

    fn record_queued(batch: &[Remap]) -> Result<(), RemapError> {
        QUEUED_SEEN.lock().unwrap().extend_from_slice(batch);
        Ok(())
    }

    /// A remap under a live buffer placed on title memory runs, as on the console, and the buffer
    /// follows its mapping from then on: its host buffer named the pages mapped there when it was made.
    #[test]
    fn a_remap_under_a_live_placed_buffer_runs_and_the_buffer_follows_its_mapping() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC;

        use crate::xs::abi::IID_RESOURCE;
        let Some(d) = super::super::entry::tests::private_device() else { return };
        let mut region = xsemu_memory::Region::reserve(None, 4 * PAGE as usize, xsemu_telemetry::Owner::TitleGraphics).unwrap();
        region.commit(0, 4 * PAGE as usize, xsemu_memory::Protect::ReadWrite).unwrap();
        let f: unsafe extern "system" fn(
            *mut c_void,
            u64,
            *const D3D12_RESOURCE_DESC,
            u32,
            *const c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> Hresult = call(d.as_raw(), "CreatePlacedResourceX");
        let mut out = std::ptr::null_mut();
        let at = region.base() + PAGE;
        // SAFETY: CreatePlacedResourceX's shape, on memory we own.
        let hr = unsafe { f(d.as_raw(), at + 0x100, &super::resources::buffer(0x1000), 0x400, std::ptr::null(), &IID_RESOURCE, &mut out) };
        if hr == E_NOTIMPL {
            skip("this host's D3D12 cannot open title memory as a heap");
            return;
        }
        let placed = take(hr, out);
        *device(&d).remap.lock().unwrap() = |_: &[Remap]| Ok(());
        let q = queue(&d, 0);
        let clear: unsafe extern "system" fn(*mut c_void, u64, u32, u32) -> Hresult = call(q.as_raw(), "ClearPageMappingsX");
        // SAFETY: a live resource of ours.
        let buffer = unsafe { downcast::<crate::xs::resource::Resource>(placed.as_raw()) }.unwrap();
        assert!(buffer.inner.whole(), "one host buffer while its pages stay");
        // SAFETY: the method's shape.
        unsafe { assert_eq!(clear(q.as_raw(), region.base() + 2 * PAGE, 2, 0), S_OK, "past the buffer") };
        assert!(buffer.inner.whole(), "a remap past it leaves it alone");
        // SAFETY: as above.
        unsafe { assert_eq!(clear(q.as_raw(), region.base(), 2, 0), S_OK, "the buffer's page among the remapped") };
        assert!(!buffer.inner.whole(), "it follows its mapping from then on");
        drop(placed);
    }
}

/// What a title's first frames reach: the pool's copy queue, `ResetX`, shading rates, scratch space,
/// allocator callbacks and enhanced barriers.
mod first_frames {
    use windows::Win32::Graphics::Direct3D12::*;

    use super::resources::DMA;
    use super::*;

    #[test]
    fn a_copy_queue_takes_dma_lists_and_reports_its_type() {
        let Some(d) = title_device() else { return };
        let create: unsafe extern "system" fn(*mut c_void, *const [u32; 4], *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateCommandQueue");
        let mut out = std::ptr::null_mut();
        // SAFETY: CreateCommandQueue's shape: type 3 (copy), priority 0, flags 0, node mask 1.
        let q = take(unsafe { create(d.as_raw(), &[3, 0, 0, 1], &IID_COMMAND_QUEUE, &mut out) }, out);
        let desc: unsafe extern "system" fn(*mut c_void, *mut [u32; 4]) = call(q.as_raw(), "GetDesc");
        let mut got = [0u32; 4];
        // SAFETY: GetDesc's shape.
        unsafe { desc(q.as_raw(), &mut got) };
        assert_eq!(got[0], 3);
        let a = allocator(&d, DMA);
        let l = list(&d, DMA, &a);
        assert_eq!(close(&l), S_OK);
        execute(&q, &[&l]);
        let f = fence(&d);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
    }

    #[test]
    fn counter_sets_are_refused_with_no_object() {
        use crate::xs::abi::IID_XBOX_COUNTER_SET;
        use crate::xs::com::E_NOTIMPL;
        let Some(d) = title_device() else { return };
        let desc = [0u64; 8];
        let f: unsafe extern "system" fn(*mut c_void, *const c_void, *const Guid, *mut *mut c_void) -> Hresult =
            call(d.as_raw(), "CreateCounterSetX");
        let mut out = std::ptr::dangling_mut::<c_void>();
        // SAFETY: the method's shape, with a description of zeros.
        assert_eq!(unsafe { f(d.as_raw(), desc.as_ptr().cast(), &IID_XBOX_COUNTER_SET, &mut out) }, E_NOTIMPL);
        assert!(out.is_null(), "no object");
    }

    #[test]
    fn reset_x_reopens_a_list() {
        let Some(d) = title_device() else { return };
        let a = allocator(&d, 0);
        let l = list(&d, 0, &a);
        assert_eq!(close(&l), S_OK);
        let reset_x: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, u32) -> Hresult = call(l.as_raw(), "ResetX");
        // SAFETY: ResetX's shape, with the console's don't-sync flags.
        assert_eq!(unsafe { reset_x(l.as_raw(), a.as_raw(), std::ptr::null_mut(), 0x6) }, S_OK);
        assert_eq!(close(&l), S_OK, "open again after ResetX");
    }

    #[test]
    fn shading_rates_scratch_space_and_allocator_callbacks_are_taken() {
        let Some(d) = title_device() else { return };
        let a = allocator(&d, 0);
        let callback: unsafe extern "system" fn(*mut c_void, *const c_void, u64) = call(a.as_raw(), "SetAllocatorCallbackX");
        // SAFETY: SetAllocatorCallbackX's shape; the callback is never called.
        unsafe { callback(a.as_raw(), std::ptr::null(), 7) };
        let l = list(&d, 0, &a);
        let rate: unsafe extern "system" fn(*mut c_void, u32, *const u32) = call(l.as_raw(), "RSSetShadingRate");
        let rate_x: unsafe extern "system" fn(*mut c_void, *const c_void) = call(l.as_raw(), "RSSetShadingRateX");
        let scratch: unsafe extern "system" fn(*mut c_void, u32, u64, u64, u32) = call(l.as_raw(), "SetShaderScratchSpaceX");
        // SAFETY (all below): the methods' shapes.
        unsafe {
            rate(l.as_raw(), 0x5, [0u32, 1].as_ptr());
            rate(l.as_raw(), 0x0, std::ptr::null());
            rate(l.as_raw(), 0xa, [1u32, 2].as_ptr());
            rate(l.as_raw(), 0x3, std::ptr::null());
            rate_x(l.as_raw(), std::ptr::null());
            scratch(l.as_raw(), 0, 0x1_0000, 0x1_0000, 4);
        }
        assert_eq!(close(&l), S_OK);
        let q = queue(&d, 0);
        execute(&q, &[&l]);
        let f = fence(&d);
        signal(&q, &f, 1);
        wait_cpu(&f, 1);
        crate::xs::entry::tests::assert_no_debug_errors();
    }

    /// Enhanced barriers of every type: a render target to a shader resource and back, a buffer, a
    /// global one, a texture barrier with no resource (every texture), and one from `UNDEFINED`,
    /// which starts from the state the last transition left.
    #[test]
    fn enhanced_barriers_of_every_type_are_recorded() {
        use crate::xs::barrier::{Buffer, Global, Group, Texture};
        let Some(d) = title_device() else { return };
        let rt = super::resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &super::resources::target(64), 0x4);
        let buf = super::resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &super::resources::buffer(256), 0);
        let mipped = D3D12_RESOURCE_DESC { MipLevels: 2, ..super::resources::target(64) };
        let mips = super::resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &mipped, 0x4);
        let uav = super::resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &super::resources::buffer_uav(256), 0x400);
        let shared = super::resources::committed(&d, D3D12_HEAP_TYPE_DEFAULT, &super::resources::target(64), 0);
        let sync = |sb: D3D12_BARRIER_SYNC, sa: D3D12_BARRIER_SYNC, ab: D3D12_BARRIER_ACCESS, aa: D3D12_BARRIER_ACCESS| Global {
            sync_before: sb.0 as u32,
            sync_after: sa.0 as u32,
            access_before: ab.0 as u32,
            access_after: aa.0 as u32,
        };
        let all = [u32::MAX, 0, 0, 0, 0, 0];
        let to_read = Texture {
            sync: sync(
                D3D12_BARRIER_SYNC_RENDER_TARGET,
                D3D12_BARRIER_SYNC_PIXEL_SHADING,
                D3D12_BARRIER_ACCESS_RENDER_TARGET,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            ),
            layout_before: D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32,
            layout_after: D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32,
            resource: rt.as_raw(),
            range: all,
            flags: 0,
        };
        let back = Texture {
            sync: sync(
                D3D12_BARRIER_SYNC_PIXEL_SHADING,
                D3D12_BARRIER_SYNC_RENDER_TARGET,
                D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                D3D12_BARRIER_ACCESS_RENDER_TARGET,
            ),
            layout_before: D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32,
            layout_after: D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32,
            ..to_read
        };
        let every = Texture { resource: std::ptr::null_mut(), ..to_read };
        let discard = Texture {
            sync: sync(D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_ACCESS_COPY_DEST),
            layout_before: u32::MAX,
            layout_after: D3D12_BARRIER_LAYOUT_COPY_DEST.0 as u32,
            ..to_read
        };
        let drawn = Texture {
            sync: sync(
                D3D12_BARRIER_SYNC_COPY,
                D3D12_BARRIER_SYNC_RENDER_TARGET,
                D3D12_BARRIER_ACCESS_COPY_DEST,
                D3D12_BARRIER_ACCESS_RENDER_TARGET,
            ),
            layout_before: D3D12_BARRIER_LAYOUT_COPY_DEST.0 as u32,
            layout_after: D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32,
            ..to_read
        };
        let all_work = sync(D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON);
        let buffer = Buffer { sync: all_work, resource: buf.as_raw(), offset: 0, size: u64::MAX };
        let mip0_read = Texture { resource: mips.as_raw(), range: [0, 1, 0, 1, 0, 1], ..to_read };
        let mip1_copy = Texture { resource: mips.as_raw(), range: [1, 1, 0, 1, 0, 1], ..discard };
        let mips_drawn = Texture { resource: mips.as_raw(), ..discard };
        let mips_drawn = Texture { layout_after: D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32, ..mips_drawn };
        let compute = |ab, aa| sync(D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_SYNC_COMPUTE_SHADING, ab, aa);
        let first_use = Buffer {
            sync: compute(D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS),
            resource: uav.as_raw(),
            offset: 0,
            size: u64::MAX,
        };
        let between = Buffer { sync: compute(D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_NO_ACCESS), ..first_use };
        let generic = Texture {
            layout_before: D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32,
            layout_after: 32,
            resource: mips.as_raw(),
            range: all,
            ..to_read
        };
        let generic_back = Texture { layout_before: 32, layout_after: D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32, ..generic };
        super::resources::run(&d, 0, |l| {
            let f: unsafe extern "system" fn(*mut c_void, u32, *const Group) = call(l.as_raw(), "Barrier");
            let group = |kind: u32, count: u32, at: *const c_void| Group { kind, count, barriers: at };
            // SAFETY (all below): Barrier's shape, with barriers alive for each call.
            unsafe {
                f(l.as_raw(), 1, &group(1, 1, (&raw const to_read).cast()));
                let mixed = [
                    group(0, 1, (&raw const all_work).cast()),
                    group(2, 1, (&raw const buffer).cast()),
                    group(1, 1, (&raw const every).cast()),
                ];
                f(l.as_raw(), 3, mixed.as_ptr());
                f(l.as_raw(), 1, &group(1, 1, (&raw const back).cast()));
                f(l.as_raw(), 1, &group(1, 1, (&raw const discard).cast()));
                f(l.as_raw(), 1, &group(1, 1, (&raw const drawn).cast()));
                f(l.as_raw(), 1, &group(1, 1, (&raw const mip0_read).cast()));
                f(l.as_raw(), 1, &group(1, 1, (&raw const mip1_copy).cast()));
                f(l.as_raw(), 1, &group(1, 1, (&raw const mips_drawn).cast()));
                f(l.as_raw(), 1, &group(1, 1, (&raw const generic).cast()));
                f(l.as_raw(), 1, &group(1, 1, (&raw const generic_back).cast()));
                f(l.as_raw(), 1, &group(2, 1, (&raw const first_use).cast()));
                f(l.as_raw(), 1, &group(2, 1, (&raw const between).cast()));
                f(l.as_raw(), 0, std::ptr::null());
            }
        });
        let common = D3D12_BARRIER_LAYOUT_COMMON.0 as u32;
        let compute_read = Texture { layout_before: common, layout_after: 32, resource: shared.as_raw(), ..generic };
        let compute_back = Texture { layout_before: 32, layout_after: common, ..compute_read };
        super::resources::run(&d, 2, |l| {
            let f: unsafe extern "system" fn(*mut c_void, u32, *const Group) = call(l.as_raw(), "Barrier");
            // SAFETY: Barrier's shape, with the barriers alive for each call.
            unsafe {
                f(l.as_raw(), 1, &Group { kind: 1, count: 1, barriers: (&raw const compute_read).cast() });
                f(l.as_raw(), 1, &Group { kind: 1, count: 1, barriers: (&raw const compute_back).cast() });
            }
        });
        crate::xs::entry::tests::assert_no_debug_errors();
    }
}

mod coverage {
    use super::super::com::{Class, coverage};
    use super::super::{allocator, descriptors, device, dxgi, fence, list, pageables, pipeline, queue, resource, signature};

    fn row<T: Class>() -> (String, Vec<&'static str>) {
        let slots = coverage::<T>();
        let built = slots.iter().filter(|(_, b)| *b).count();
        let unbuilt: Vec<_> = slots.iter().filter(|(_, b)| !b).map(|(m, _)| *m).collect();
        (format!("| `{}` | {} | {} | {} |", T::IFACE.layout().name, slots.len(), built, unbuilt.len()), unbuilt)
    }

    #[test]
    fn the_coverage_table_is_the_tables_the_core_hands_out() {
        let rows = [
            row::<device::Device>(),
            row::<queue::Queue>(),
            row::<list::GraphicsList>(),
            row::<list::DmaList>(),
            row::<allocator::Allocator>(),
            row::<fence::Fence>(),
            row::<resource::Resource>(),
            row::<pageables::Heap>(),
            row::<descriptors::DescriptorHeap>(),
            row::<signature::RootSignature>(),
            row::<pipeline::PipelineState>(),
            row::<pageables::QueryHeap>(),
            row::<pageables::CommandSignature>(),
            row::<signature::Blob>(),
            row::<signature::RootSignatureDeserializer>(),
            row::<signature::VersionedRootSignatureDeserializer>(),
            row::<dxgi::DxgiDevice>(),
            row::<dxgi::DxgiAdapter>(),
            row::<dxgi::DxgiOutput>(),
            row::<dxgi::DxgiFactory>(),
        ];
        let mut table = String::from("| Interface | Slots | Built | Trapped |\n|---|---|---|---|\n");
        for (line, unbuilt) in &rows {
            table.push_str(line);
            table.push('\n');
            if std::env::var_os("XSEMU_COVERAGE_UNBUILT").is_some() {
                println!("{line} {unbuilt:?}");
            }
        }
        let (functions, iids) = (super::super::entry::functions().len(), super::super::abi::IID_EXPORTS.len());
        table.push_str(&format!("\n`d3d12_xs` exports the kernel binds: {functions} functions and {iids} IIDs.\n"));
        let doc = include_str!("../../COVERAGE.md");
        let between = doc.split("<!-- table -->").nth(1).unwrap_or_default().replace("\r\n", "\n");
        assert_eq!(between.trim(), table.trim(), "COVERAGE.md's table is stale; it is now:\n{table}");
    }
}
