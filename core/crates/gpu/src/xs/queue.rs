//! Command queues. `ExecuteCommandLists`, `Signal` and `Wait` on a console queue go, in order, to
//! that queue's submit thread and return at once; the submit thread makes the host calls
//! (docs/core/ARCHITECTURE.md, section 6.2). Console queues aren't thread-safe, so titles
//! serialise their own calls and the Core adds no lock on that path beyond the channel.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAGS, D3D12_COMMAND_QUEUE_PRIORITY_HIGH, D3D12_COMMAND_QUEUE_PRIORITY_NORMAL,
    D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_TILE_REGION_SIZE, D3D12_TILED_RESOURCE_COORDINATE, ID3D12CommandList,
    ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;
use xsemu_memory::pages::{RemapError, Remapper};
use xsemu_telemetry::Owner;
use xsemu_telemetry::alloc::owner_scope;
use xsemu_telemetry::thread::{Role, spawn};

use super::abi::{Edition, Iface};
use super::allocator::{Kind, Segment};
use super::com::{Class, Com, ComPtr, E_FAIL, E_INVALIDARG, E_NOTIMPL, Hresult, S_OK, Unknown, downcast};
use super::device::Device;
use super::fence::Fence;
use super::frame::{PlaneParams, ScreenFrame};
use super::list::{Batch, recorder};
use super::pages::{self, PAGE, Range, Remap};
use super::timing::Timer;
use super::{failures, labels};

/// The PC-shaped queue description (`CreateCommandQueue`, `GetDesc`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct QueueDesc {
    pub kind: u32,
    pub priority: i32,
    pub flags: u32,
    pub node_mask: u32,
}

/// `CreateCommandQueueX`'s description: the engine or pipe and the queue on it instead of a
/// priority, which moves into bits 24-27 of the flags.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct QueueDescX {
    pub kind: u32,
    pub flags: u32,
    pub engine_or_pipe: u32,
    pub queue_index: u32,
}

const PRIORITY_MASK: u32 = 0x0f00_0000;

/// The console's queue priority (bits 24-27: 3, 5 and 7 are above medium) folded onto the host's
/// normal and high.
fn host_priority(flags: u32, pc_priority: i32) -> i32 {
    let console = (flags & PRIORITY_MASK) >> 24;
    if matches!(console, 3 | 5 | 7) || pc_priority >= D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0 {
        D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0
    } else {
        D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0
    }
}

enum Op {
    Execute(Vec<Batch>),
    Signal(ID3D12Fence, u64),
    Wait(ID3D12Fence, u64),
    Event(u32, Vec<u8>),
    Marker(u32, Vec<u8>),
    EndEvent,
    Present(ScreenFrame, ComPtr<Device>),
    Remap(Remapping),
}

/// A page remap waiting for the queue's work before it.
struct Remapping {
    remaps: Vec<Remap>,
    remap: Remapper,
    device: ComPtr<Device>,
    /// `PENDING` until the submit thread takes it (`RUNNING`) or its caller gives up (`CANCELLED`).
    state: Arc<AtomicU8>,
    /// Where its caller waits for the outcome; none when it returned once the remap was queued, its failures logged at
    /// `site` instead.
    done: Option<Sender<Remapped>>,
    site: &'static str,
}

const PENDING: u8 = 0;
const RUNNING: u8 = 1;
const CANCELLED: u8 = 2;

enum Remapped {
    Done,
    /// The queue's work before it didn't finish in `labels::LIMIT`; nothing was remapped.
    Busy,
    Refused(RemapError),
}

// SAFETY: host fences are free-threaded; segments are `Send`.
unsafe impl Send for Op {}

/// The queue object's own field at +0x10 (24 bytes in all).
#[repr(C)]
pub struct QueueFields {
    pub kind: u32,
    _pad: u32,
}

#[repr(C)]
pub struct Queue {
    pub fields: QueueFields,
    pub host: ID3D12CommandQueue,
    pub kind: Kind,
    /// `direct0`, `dma1`, …: its submit thread's and its GPU time's name.
    pub name: String,
    desc: QueueDesc,
    ops: Option<Sender<Op>>,
    thread: Option<JoinHandle<()>>,
    /// Lists executed while open, for the queue's `KickoffX`.
    streaming: Mutex<Vec<Unknown>>,
    /// Signalled after the work before each `PresentX`: the presenter waits on it, on this
    /// queue's own timeline.
    present_fence: ID3D12Fence,
    presents: AtomicU64,
    submitted: Arc<Submitted>,
    device: ComPtr<Device>,
}

/// A queue's count of `ExecuteCommandLists` calls and the host fence its submit thread signals after each
/// one's work, so the device can tell when what every queue had been given by some moment is done.
pub struct Submitted {
    fence: ID3D12Fence,
    issued: AtomicU64,
    /// Held from a submit's count to its signal's send, so the counts reach the submit thread in order.
    order: Mutex<()>,
}

// SAFETY: host fences are free-threaded.
unsafe impl Send for Submitted {}
// SAFETY: as above.
unsafe impl Sync for Submitted {}

impl Submitted {
    /// The fence and the count of submits given to the queue so far.
    pub fn now(&self) -> (ID3D12Fence, u64) {
        (self.fence.clone(), self.issued.load(Ordering::Acquire))
    }

    /// Whether the GPU has finished everything given to the queue.
    pub fn done(&self) -> bool {
        // SAFETY: a plain query on a live fence.
        (unsafe { self.fence.GetCompletedValue() }) >= self.issued.load(Ordering::Acquire)
    }
}

/// How often an idle submit thread reads its queue's finished timestamps.
const HARVEST: std::time::Duration = std::time::Duration::from_millis(100);

static QUEUES: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

/// `PresentX` calls on every queue, since the process started.
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// The title's presents so far.
pub fn presents() -> u64 {
    PRESENTS.load(Ordering::Relaxed)
}

impl Queue {
    /// A queue of `kind` the title asked for as type `console`, which its `GetDesc` reports.
    pub fn new(device: ComPtr<Device>, kind: Kind, console: u32, flags: u32, pc_priority: i32) -> windows::core::Result<Queue> {
        let host_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: kind.host(),
            Priority: host_priority(flags, pc_priority),
            Flags: D3D12_COMMAND_QUEUE_FLAGS((flags & !PRIORITY_MASK) as i32 & 1),
            NodeMask: 0,
        };
        // SAFETY: a valid device and description.
        let host: ID3D12CommandQueue = unsafe { device.inner.gpu.device.CreateCommandQueue(&host_desc)? };
        // SAFETY: a valid device.
        let present_fence: ID3D12Fence = unsafe { device.inner.gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
        // SAFETY: a valid device.
        let fence: ID3D12Fence = unsafe { device.inner.gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
        let submitted = Arc::new(Submitted { fence, issued: AtomicU64::new(0), order: Mutex::new(()) });
        device.inner.add_queue(&submitted);
        let (tx, rx) = channel::<Op>();
        let submit = host.clone();
        let n = QUEUES[kind as usize].fetch_add(1, Ordering::Relaxed);
        let name = format!("{}{n}", kind.label());
        let mut timer = Timer::new(&device.inner.gpu.device, &host, kind, &name);
        let mut idle = Idle::new(&device.inner.gpu.device)?;
        let thread_name = format!("gpu.submit/{name}");
        let thread = spawn(&thread_name, Role::GpuSubmit, move || {
            let _scope = owner_scope(Owner::GpuObjects);
            loop {
                match rx.recv_timeout(HARVEST) {
                    Ok(op) => run(&submit, &mut timer, &mut idle, op),
                    Err(RecvTimeoutError::Timeout) => {
                        crate::removed::check(&idle.device);
                        if let Some(t) = &mut timer {
                            t.harvest();
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .map_err(|e| windows::core::Error::new(windows::core::HRESULT(super::com::E_FAIL), e.to_string()))?;
        Ok(Queue {
            fields: QueueFields { kind: console, _pad: 0 },
            host,
            kind,
            name,
            desc: QueueDesc { kind: console, priority: pc_priority, flags, node_mask: 0 },
            ops: Some(tx),
            thread: Some(thread),
            streaming: Mutex::new(Vec::new()),
            present_fence,
            presents: AtomicU64::new(0),
            submitted,
            device,
        })
    }

    fn send(&self, op: Op) {
        if let Some(tx) = &self.ops {
            let _ = tx.send(op);
        }
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.ops = None;
        let streaming = std::mem::take(&mut *self.streaming.lock().unwrap_or_else(|e| e.into_inner()));
        for u in &streaming {
            // SAFETY: the queue holds a reference to each.
            if let Some(r) = unsafe { recorder(u.as_raw()) } {
                r.abandon_stream();
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The submit thread's side of one operation.
fn run(host: &ID3D12CommandQueue, timer: &mut Option<Timer>, idle: &mut Idle, op: Op) {
    // SAFETY (whole function): a valid host queue; fences and lists are live while held here.
    match op {
        Op::Execute(batches) => {
            let mut ready: Vec<Arc<Segment>> = Vec::new();
            for b in batches {
                match b {
                    Batch::Closed(segments) => {
                        for s in segments {
                            add(host, timer, idle, &mut ready, s);
                        }
                    }
                    Batch::Stream(rx) => {
                        execute(host, timer, &mut ready);
                        loop {
                            match rx.recv_timeout(HARVEST) {
                                Ok(s) => {
                                    add(host, timer, idle, &mut ready, s);
                                    execute(host, timer, &mut ready);
                                }
                                Err(RecvTimeoutError::Timeout) => {
                                    crate::removed::check(&idle.device);
                                }
                                Err(RecvTimeoutError::Disconnected) => break,
                            }
                        }
                    }
                }
            }
            execute(host, timer, &mut ready);
        }
        Op::Signal(f, v) => {
            // SAFETY: as above.
            let _ = unsafe { host.Signal(&f, v) };
        }
        Op::Wait(f, v) => {
            // SAFETY: as above.
            let _ = unsafe { host.Wait(&f, v) };
        }
        // SAFETY: the title's PIX payload, copied when the call was made.
        Op::Event(meta, data) => unsafe { host.BeginEvent(meta, Some(data.as_ptr().cast()), data.len() as u32) },
        // SAFETY: as above.
        Op::Marker(meta, data) => unsafe { host.SetMarker(meta, Some(data.as_ptr().cast()), data.len() as u32) },
        // SAFETY: as above.
        Op::EndEvent => unsafe { host.EndEvent() },
        Op::Present(frame, device) => {
            // SAFETY: as above.
            if unsafe { host.Signal(&frame.fence, frame.value) }.is_ok() {
                device.inner.frames.deliver(frame);
            }
        }
        Op::Remap(r) => {
            if r.state.load(Ordering::Acquire) == CANCELLED {
                return;
            }
            let Some(done) = &r.done else {
                let _applied = Applied(&r.device);
                if r.device.inner.dropped_remap.load(Ordering::Relaxed) != 0 {
                    return;
                }
                let mut said = false;
                let mut refused_since = None;
                loop {
                    match idle.drain(host) {
                        Drain::Done => break,
                        _ if crate::removed::check(&idle.device) => return,
                        Drain::Refused(hr) => {
                            let since = *refused_since.get_or_insert_with(std::time::Instant::now);
                            if since.elapsed() < labels::LIMIT {
                                std::thread::sleep(std::time::Duration::from_millis(1));
                                continue;
                            }
                            r.device.inner.dropped_remap.store(hr, Ordering::Relaxed);
                            failures::failed(hr, r.site, || {
                                format!(
                                    "the host refused the signal after the queue's work before the remap for {:?}; nothing remapped, and every later remap fails",
                                    labels::LIMIT
                                )
                            });
                            return;
                        }
                        Drain::Late => {
                            if !std::mem::replace(&mut said, true) {
                                failures::failed(E_FAIL, r.site, || {
                                    format!(
                                        "the queue's work before the remap didn't finish in {:?}; the remap waits for it",
                                        labels::LIMIT
                                    )
                                });
                            }
                        }
                    }
                }
                match apply(&r) {
                    Remapped::Refused(RemapError::Unavailable) => {
                        failures::failed(E_NOTIMPL, r.site, || format!("{}", RemapError::Unavailable))
                    }
                    Remapped::Refused(e) => failures::failed(E_FAIL, r.site, || format!("the memory model refused the remap: {e}")),
                    _ => S_OK,
                };
                return;
            };
            if !idle.wait(host) {
                let _ = done.send(Remapped::Busy);
                return;
            }
            if r.state.compare_exchange(PENDING, RUNNING, Ordering::AcqRel, Ordering::Acquire).is_err() {
                return;
            }
            let _ = done.send(apply(&r));
        }
    }
}

/// Counts a queued remap as applied, or dropped, when it goes.
struct Applied<'a>(&'a ComPtr<Device>);

impl Drop for Applied<'_> {
    fn drop(&mut self) {
        self.0.inner.unapplied_remaps.done();
    }
}

/// Remaps `r`'s pages, and the buffers placed over them and the pages raw views named follow their mapping.
fn apply(r: &Remapping) -> Remapped {
    let _remapping = super::resource::remapping();
    match (r.remap)(&r.remaps) {
        Ok(()) => {
            let device = &r.device.inner;
            for m in &r.remaps {
                super::resource::remapped_under(m.at, m.pages * PAGE);
                device.chunks.follow_raw(&device.gpu.device, &device.bindless, m.at, m.at + m.pages * PAGE);
                device.bindless.resource_changed(m.at, m.pages * PAGE);
            }
            Remapped::Done
        }
        Err(e) => Remapped::Refused(e),
    }
}

/// One host `ExecuteCommandLists` for the segments gathered so far.
/// A fence of the submit thread's own, to know when the queue's work so far is done.
struct Idle {
    device: ID3D12Device,
    fence: ID3D12Fence,
    event: HANDLE,
    value: u64,
}

impl Idle {
    fn new(device: &ID3D12Device) -> windows::core::Result<Idle> {
        // SAFETY: a valid device; a plain auto-reset event, closed in the drop.
        unsafe {
            Ok(Idle {
                device: device.clone(),
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                event: CreateEventW(None, false, false, None)?,
                value: 0,
            })
        }
    }

    /// Blocks until the GPU has finished everything submitted to `host` so far, or for at most
    /// `labels::LIMIT`; false on the latter, or when the host refused the drain's signal.
    fn wait(&mut self, host: &ID3D12CommandQueue) -> bool {
        matches!(self.drain(host), Drain::Done)
    }

    /// [`Idle::wait`], saying why it ended. The fence's value decides: a drain that timed out
    /// leaves its registration behind, which may set the event early for a later one.
    fn drain(&mut self, host: &ID3D12CommandQueue) -> Drain {
        self.value += 1;
        let end = std::time::Instant::now() + labels::LIMIT;
        // SAFETY: a valid queue, fence and event.
        unsafe {
            if let Err(e) = host.Signal(&self.fence, self.value).and_then(|()| self.fence.SetEventOnCompletion(self.value, self.event)) {
                return Drain::Refused(e.code().0);
            }
            loop {
                if self.fence.GetCompletedValue() >= self.value {
                    return Drain::Done;
                }
                let left = end.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return Drain::Late;
                }
                WaitForSingleObject(self.event, left.as_millis().max(1) as u32);
            }
        }
    }
}

/// How a drain ended.
enum Drain {
    Done,
    /// Not done in `labels::LIMIT`.
    Late,
    /// The host refused its signal, with this result.
    Refused(Hresult),
}

// SAFETY: a fence is free-threaded and the event is a kernel handle; the submit thread alone uses them.
unsafe impl Send for Idle {}

impl Drop for Idle {
    fn drop(&mut self) {
        // SAFETY: our own event.
        let _ = unsafe { CloseHandle(self.event) };
    }
}

/// Adds a segment to the work about to run. One that waits on title memory first runs the work
/// before it and lets it finish, as the console's wait comes after it, then waits for the word.
fn add(host: &ID3D12CommandQueue, timer: &mut Option<Timer>, idle: &mut Idle, ready: &mut Vec<Arc<Segment>>, s: Arc<Segment>) {
    if let Some((fence, value)) = &s.signal {
        execute(host, timer, ready);
        // SAFETY: a valid queue and fence.
        let _ = unsafe { host.Signal(fence, *value) };
    }
    if let Some(w) = s.wait {
        execute(host, timer, ready);
        if !idle.wait(host) {
            failures::failed(
                E_FAIL,
                "ID3D12GraphicsCommandList::Wait*BitValueX (the work before it didn't finish; the queue runs on)",
                || format!("{w:?}"),
            );
        } else if w.gpu_only {
            failures::failed(
                E_NOTIMPL,
                "ID3D12GraphicsCommandList::Wait*BitValueX (a word only the GPU sees: waited for this queue's work only)",
                || format!("{w:?}"),
            );
        } else if !w.until(labels::LIMIT) {
            failures::failed(E_FAIL, "ID3D12GraphicsCommandList::Wait*BitValueX (the word never passed; the queue runs on)", || {
                format!("{w:?}")
            });
        }
    }
    ready.push(s);
}

fn execute(host: &ID3D12CommandQueue, timer: &mut Option<Timer>, segments: &mut Vec<Arc<Segment>>) {
    if segments.is_empty() {
        return;
    }
    let lists: Vec<Option<ID3D12CommandList>> = segments.iter().map(|s| s.list().cast().ok()).collect();
    match timer {
        Some(t) => t.execute(host, &lists),
        // SAFETY: closed host lists of this queue's type.
        None => unsafe { host.ExecuteCommandLists(&lists) },
    }
    segments.clear();
}

type This = *mut Com<Queue>;

fn this<'a>(p: This) -> &'a Queue {
    // SAFETY: the table only reaches these functions through our queues.
    unsafe { &(*p).inner }
}

impl Class for Queue {
    const IFACE: Iface = Iface::CommandQueue;

    fn edition(&self) -> Edition {
        self.device.inner.edition
    }

    fn methods() -> Vec<(&'static str, usize)> {
        vec![
            ("ExecuteCommandLists", execute_lists as *const () as usize),
            ("ExecuteCommandLists2X", execute_lists_x as *const () as usize),
            ("SetMarker", set_marker as *const () as usize),
            ("BeginEvent", begin_event as *const () as usize),
            ("EndEvent", end_event as *const () as usize),
            ("InsertGpuMarker", insert_gpu_marker as *const () as usize),
            ("InsertTimingMarker", insert_timing_marker as *const () as usize),
            ("Signal", signal as *const () as usize),
            ("SignalX", signal_x as *const () as usize),
            ("Signal2X", signal_2x as *const () as usize),
            ("Wait", wait as *const () as usize),
            ("WaitX", wait_x as *const () as usize),
            ("GetTimestampFrequency", timestamp_frequency as *const () as usize),
            ("GetClockCalibration", clock_calibration as *const () as usize),
            ("KickoffX", kickoff as *const () as usize),
            ("PresentX", present_x as *const () as usize),
            ("CopyPageMappingsX", copy_page_mappings as *const () as usize),
            ("UpdateTileMappings", update_tile_mappings as *const () as usize),
            ("CopyTileMappings", copy_tile_mappings as *const () as usize),
            ("ClearPageMappingsX", clear_page_mappings as *const () as usize),
            ("CopyPageMappingsBatchX", copy_page_mappings_batch as *const () as usize),
            ("GetDesc", get_desc as *const () as usize),
        ]
    }

    fn parent(&self) -> Option<Unknown> {
        Some(self.device.clone().into())
    }

    fn named(&self, name: &[u16]) {
        super::device::name_host(&self.host, name);
    }
}

unsafe extern "system" fn execute_lists(p: This, count: u32, lists: *const *mut c_void) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Submit);
    let q = this(p);
    if lists.is_null() {
        return;
    }
    super::activity::add(super::activity::Count::Submit, 1);
    super::activity::add(super::activity::Count::SubmittedList, u64::from(count));
    q.device.inner.sync_descriptors();
    if let Some((fence, value)) = q.device.inner.fills.run(&q.device.inner) {
        q.send(Op::Wait(fence, value));
    }
    // SAFETY: the title's array of `count` list pointers.
    let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
    if super::frame_diag::recording() {
        // SAFETY: each is a live list pointer.
        let ids = lists.iter().filter_map(|&l| unsafe { recorder(l) }).map(|r| r as *const _ as usize).collect();
        super::frame_diag::execute(p as usize, q.kind.label(), ids);
    }
    let mut batches = Vec::with_capacity(lists.len());
    for &l in lists {
        // SAFETY: each is a live list pointer.
        let Some(rec) = (unsafe { recorder(l) }) else {
            eprintln!("xsemu-core: d3d12_xs: ExecuteCommandLists got an object that isn't a command list; skipped");
            continue;
        };
        if rec.kind != q.kind {
            eprintln!("xsemu-core: d3d12_xs: a {} list was executed on a {} queue; skipped", rec.kind.label(), q.kind.label());
            continue;
        }
        match rec.submit() {
            Ok(b) => {
                if matches!(b, Batch::Stream(_)) {
                    // SAFETY: a live list of ours.
                    let mut s = q.streaming.lock().unwrap_or_else(|e| e.into_inner());
                    s.retain(|u| {
                        // SAFETY: the queue holds a reference to each.
                        unsafe { recorder(u.as_raw()) }.is_some_and(|r| r.is_streaming())
                    });
                    s.extend(unsafe { Unknown::add_ref(l) });
                }
                batches.push(b);
            }
            Err(e) => eprintln!("xsemu-core: d3d12_xs: ExecuteCommandLists: {e}"),
        }
    }
    let _order = q.submitted.order.lock().unwrap_or_else(|e| e.into_inner());
    let n = q.submitted.issued.fetch_add(1, Ordering::AcqRel) + 1;
    q.send(Op::Execute(batches));
    q.send(Op::Signal(q.submitted.fence.clone(), n));
}

/// `ExecuteCommandLists2X(count, lists, frame token, flags)`: the token ties the work to a frame
/// for the console's statistics; the lists run as with `ExecuteCommandLists`.
unsafe extern "system" fn execute_lists_x(p: This, count: u32, lists: *const *mut c_void, _token: u64, _flags: u32) {
    // SAFETY: same shape for the first three arguments.
    unsafe { execute_lists(p, count, lists) }
}

fn payload(data: *const c_void, size: u32) -> Vec<u8> {
    if data.is_null() {
        return Vec::new();
    }
    // SAFETY: the title's PIX payload of `size` bytes.
    unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) }.to_vec()
}

/// `PresentX(plane count, planes, parameters)`: the planes reach the screen once everything this
/// queue ran before has finished on the host. The parameters (immediate threshold, extended
/// descriptions, flags) tune the console's flip timing, which the Core's presenter owns.
unsafe extern "system" fn present_x(p: This, count: u32, planes: *const PlaneParams, _params: *const c_void) -> Hresult {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Present);
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        let called = super::frame::now();
        // SAFETY: the title's plane array.
        let (token, planes) = match unsafe { super::frame::planes(count, planes) } {
            Ok(v) => v,
            Err(hr) => return hr,
        };
        let q = this(p);
        let frames = &q.device.inner.frames;
        let value = q.presents.fetch_add(1, Ordering::AcqRel) + 1;
        PRESENTS.fetch_add(1, Ordering::Relaxed);
        let fence = q.present_fence.clone();
        let diagnosed: Option<Vec<_>> = super::frame_diag::armed().then(|| planes.iter().map(|p| p.resource.clone()).collect());
        frames.presented(token, called);
        super::compile::new_frame();
        super::feeds::new_frame();
        q.send(Op::Present(ScreenFrame { token, planes, fence: fence.clone(), value }, q.device.clone()));
        if let Some(resources) = diagnosed {
            super::frame_diag::present(&q.device.inner.gpu.device, p as usize, &resources, &fence, value);
        }
        super::activity::add(super::activity::Count::Present, 1);
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12CommandQueue::PresentX", || {
        format!("p = {:?}, count = {:?}, planes = {:?}, params = {:?}", p, count, planes, _params)
    })
}

/// Maps pool pages as `batches` say once the queue's work before it is done, as the console's
/// remap waits for the work that may still use the old pages, and returns when they are mapped; under
/// `gpu.queued_remaps`, returns once they are checked and queued, as a queue method does, the queue's
/// signals and presents after it waiting for it on the submit thread.
fn remap(q: &Queue, site: &'static str, batches: &[(u64, Vec<Range>)], pool: u64, pool_pages: u64) -> Hresult {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Remap);
    let _scope = owner_scope(Owner::GpuObjects);
    let fail = |hr: Hresult, why: String| failures::failed(hr, site, || why);
    let remaps = match pages::plan(batches.iter().map(|(at, r)| (*at, &r[..])), pool, pool_pages) {
        Ok(r) => r,
        Err(why) => return fail(E_INVALIDARG, format!("pool {pool:#x} of {pool_pages} pages: {why:?}")),
    };
    apply_remaps(q, site, remaps)
}

/// Applies `remaps` as [`remap`] does, once the queue's work before them is done.
fn apply_remaps(q: &Queue, site: &'static str, remaps: Vec<Remap>) -> Hresult {
    let fail = |hr: Hresult, why: String| failures::failed(hr, site, || why);
    if remaps.is_empty() {
        return S_OK;
    }
    let dropped = q.device.inner.dropped_remap.load(Ordering::Relaxed);
    if dropped != 0 {
        return fail(dropped, "an earlier queued remap was dropped: the host refused the queue's signal before it".into());
    }
    let remap = *q.device.inner.remap.lock().unwrap_or_else(|e| e.into_inner());
    let state = Arc::new(AtomicU8::new(PENDING));
    if q.device.inner.queued_remaps.load(Ordering::Relaxed) {
        q.device.inner.unapplied_remaps.add();
        q.send(Op::Remap(Remapping { remaps, remap, device: q.device.clone(), state, done: None, site }));
        return S_OK;
    }
    let (done, result) = channel();
    q.send(Op::Remap(Remapping { remaps, remap, device: q.device.clone(), state: state.clone(), done: Some(done), site }));
    let outcome = match result.recv_timeout(labels::LIMIT * 2) {
        Ok(o) => o,
        // Not taken yet: it never runs. Taken: it is running and answers soon.
        Err(_) if state.compare_exchange(PENDING, CANCELLED, Ordering::AcqRel, Ordering::Acquire).is_ok() => {
            return fail(E_FAIL, format!("the queue didn't reach the remap in {:?}; cancelled", labels::LIMIT * 2));
        }
        Err(_) => result.recv().unwrap_or(Remapped::Busy),
    };
    match outcome {
        Remapped::Done => S_OK,
        Remapped::Busy => fail(E_FAIL, format!("the queue's work before the remap didn't finish in {:?}; nothing remapped", labels::LIMIT)),
        Remapped::Refused(RemapError::Unavailable) => fail(E_NOTIMPL, format!("{}", RemapError::Unavailable)),
        Remapped::Refused(e) => fail(E_FAIL, format!("the memory model refused the remap: {e}")),
    }
}

/// A reserved resource's tiles as pages: each tile's byte offset from the resource's address. A buffer's tile N is
/// the 64 KiB page N; a texture's is the page of its console layout that holds the tile (`xg_layout::Tiling`).
pub(super) struct Tiles<'a> {
    resource: &'a super::resource::Resource,
    texture: Option<crate::formats::xg_layout::Tiling>,
    /// Tiles in all.
    count: u64,
}

impl<'a> Tiles<'a> {
    /// `r`'s tiles; none for a resource that isn't reserved or a texture whose layout has no page tiles, with why.
    pub(super) fn of(r: &'a super::resource::Resource) -> Result<Self, (Hresult, String)> {
        let Some(reserved) = r.reserved_bytes() else {
            return Err((E_INVALIDARG, format!("resource at {:#x} isn't a reserved resource", r.address)));
        };
        if r.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            return Ok(Tiles { resource: r, texture: None, count: reserved / PAGE });
        }
        let surface = super::states::texture_surface(super::resource::console_desc(&r.desc))
            .map_err(|hr| (E_NOTIMPL, format!("a texture at {:#x}: no console layout ({hr:#x})", r.address)))?;
        let tiling =
            crate::formats::xg_layout::Tiling::new(surface).map_err(|why| (E_NOTIMPL, format!("a texture at {:#x}: {why}", r.address)))?;
        let count = tiling.tiles();
        Ok(Tiles { resource: r, texture: Some(tiling), count })
    }

    /// Whether the resource is a texture, whose tiles are pages of its console layout.
    pub(super) fn is_texture(&self) -> bool {
        self.texture.is_some()
    }

    /// The tiles one region names, in order: from `start` (null: the first), `size` tiles (null: one, or every tile
    /// when `whole`), a box of them across, down and deep, or that many in the resource's tile order.
    pub(super) fn region(
        &self,
        start: Option<D3D12_TILED_RESOURCE_COORDINATE>,
        size: Option<D3D12_TILE_REGION_SIZE>,
        whole: bool,
    ) -> Result<Vec<u64>, String> {
        let start = start.unwrap_or_default();
        let at = |x: u32, y: u32, z: u32| -> Result<u64, String> {
            let Some(t) = &self.texture else {
                return if y == 0 && z == 0 && start.Subresource == 0 && u64::from(x) < self.count {
                    Ok(u64::from(x))
                } else {
                    Err(format!("buffer tile ({x}, {y}, {z}) of subresource {} past its {} tiles", start.Subresource, self.count))
                };
            };
            let tile = crate::formats::xg_layout::TileAt { x, y, z, subresource: start.Subresource };
            t.index(tile).ok_or_else(|| format!("tile {tile:?} is outside the texture"))
        };
        let first = at(start.X, start.Y, start.Z)?;
        let indices: Vec<u64> = match size {
            Some(s) if s.UseBox.as_bool() => {
                let mut v = Vec::with_capacity((s.Width * u32::from(s.Height) * u32::from(s.Depth)) as usize);
                for z in 0..u32::from(s.Depth) {
                    for y in 0..u32::from(s.Height) {
                        for x in 0..s.Width {
                            v.push(at(start.X + x, start.Y + y, start.Z + z)?);
                        }
                    }
                }
                v
            }
            Some(s) => (first..first.saturating_add(u64::from(s.NumTiles))).collect(),
            None if whole => (0..self.count).collect(),
            None => vec![first],
        };
        if let Some(&past) = indices.iter().find(|&&i| i >= self.count) {
            return Err(format!("tile {past} past the resource's {}", self.count));
        }
        indices.iter().map(|&i| self.page(i)).collect()
    }

    /// The byte offset of tile `index`'s page.
    fn page(&self, index: u64) -> Result<u64, String> {
        let at = match &self.texture {
            None => Some(index * PAGE),
            Some(t) => t.page(index),
        };
        at.filter(|&at| self.resource.reserved_bytes().is_some_and(|len| at + PAGE <= len))
            .ok_or_else(|| format!("tile {index} has no page in the resource's address space"))
    }
}

/// `UpdateTileMappings(resource, regions, starts, sizes, heap, ranges, flags, heap offsets, tile counts, flags)`: the
/// resource's tiles listed by its regions, in order, get the heap's tiles its ranges list, in order, through the
/// page remaps the page pools use. A reserved resource's tile is a 64 KiB page in address space of its own: a
/// buffer's the page at its address plus 64 KiB per tile, a texture's the page its console layout keeps the tile in
/// ([`Tiles`]), so the texture is filled from the heap's pages as any texture placed on title memory is.
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn update_tile_mappings(
    p: This,
    resource: *mut c_void,
    region_count: u32,
    starts: *const D3D12_TILED_RESOURCE_COORDINATE,
    sizes: *const D3D12_TILE_REGION_SIZE,
    heap: *mut c_void,
    range_count: u32,
    range_flags: *const u32,
    heap_starts: *const u32,
    range_tiles: *const u32,
    _flags: u32,
) -> Hresult {
    const SITE: &str = "ID3D12CommandQueue::UpdateTileMappings";
    let _scope = owner_scope(Owner::GpuObjects);
    let fail = |hr: Hresult, why: String| failures::failed(hr, SITE, || why);
    // SAFETY: the title's resource pointer.
    let Some(r) = (unsafe { downcast::<super::resource::Resource>(resource) }) else {
        return fail(E_INVALIDARG, format!("resource {resource:?} isn't one of the Core's"));
    };
    let resource_tiles = match Tiles::of(&r.inner) {
        Ok(t) => t,
        Err((hr, why)) => return fail(hr, why),
    };
    // SAFETY: the title's arrays of `region_count` and `range_count` entries, each one null or that long.
    let read = |at: *const u32, n: u32| {
        (!at.is_null()).then(|| (0..n as usize).map(|i| unsafe { at.add(i).read_unaligned() }).collect::<Vec<_>>())
    };
    let mut tiles: Vec<u64> = Vec::new();
    for i in 0..region_count as usize {
        // SAFETY: as above.
        let start = (!starts.is_null()).then(|| unsafe { starts.add(i).read_unaligned() });
        // SAFETY: as above.
        let size = (!sizes.is_null()).then(|| unsafe { sizes.add(i).read_unaligned() });
        match resource_tiles.region(start, size, starts.is_null() && region_count == 1) {
            Ok(t) => tiles.extend(t),
            Err(why) => return fail(E_INVALIDARG, format!("region {i}: {why}")),
        }
    }
    // SAFETY: the title's heap pointer, or null for ranges that map no heap tiles.
    let heap = unsafe { downcast::<super::pageables::Heap>(heap) };
    let flags = read(range_flags, range_count);
    let offsets = read(heap_starts, range_count);
    let counts = read(range_tiles, range_count);
    const NULL: u32 = 1;
    const SKIP: u32 = 2;
    const REUSE_SINGLE_TILE: u32 = 4;
    let mut remaps: Vec<Remap> = Vec::new();
    let mut next = 0usize;
    for k in 0..range_count as usize {
        let flag = flags.as_ref().map_or(0, |f| f[k]);
        let n = counts.as_ref().map_or(tiles.len() - next, |c| c[k] as usize);
        let Some(run) = tiles.get(next..next + n) else {
            return fail(E_INVALIDARG, format!("range {k}: {n} tiles past the regions' {}", tiles.len()));
        };
        next += n;
        if flag & SKIP != 0 {
            continue;
        }
        let source = |j: u64| -> Result<pages::Source, String> {
            if flag & NULL != 0 {
                return Ok(pages::Source::Nothing);
            }
            let (Some(h), Some(o)) = (heap, offsets.as_ref()) else {
                return Err(format!("range {k} maps heap tiles with no heap or offsets"));
            };
            let single = flag & REUSE_SINGLE_TILE != 0;
            let tile = u64::from(o[k]) + if single { 0 } else { j };
            let at = h.inner.address(tile * PAGE, PAGE).ok_or_else(|| format!("range {k}: heap tile {tile} past its heap"))?;
            Ok(if single { pages::Source::Repeat(at) } else { pages::Source::Run(at) })
        };
        for (j, &offset) in run.iter().enumerate() {
            let from = match source(j as u64) {
                Ok(f) => f,
                Err(why) => return fail(E_INVALIDARG, why),
            };
            push_page(&mut remaps, r.inner.address + offset, from);
        }
    }
    apply_remaps(this(p), SITE, remaps)
}

/// Adds the page at `at` mapped from `from` to `remaps`, as one more page of the last remap where it runs on from it.
fn push_page(remaps: &mut Vec<Remap>, at: u64, from: pages::Source) {
    match remaps.last_mut() {
        Some(last) if last.at + last.pages * PAGE == at && continues(last, from) => last.pages += 1,
        _ => remaps.push(Remap { at, pages: 1, from }),
    }
}

/// Whether one more page from `from` runs on from `last`: the next page of a run, the same repeated page, or no page.
fn continues(last: &Remap, from: pages::Source) -> bool {
    match (last.from, from) {
        (pages::Source::Run(a), pages::Source::Run(b)) => b == a + last.pages * PAGE,
        (pages::Source::Repeat(a), pages::Source::Repeat(b)) => a == b,
        (pages::Source::Nothing, pages::Source::Nothing) => true,
        _ => false,
    }
}

/// `CopyTileMappings(dst, dst start, src, src start, size, flags)`: the destination's tiles get the pages the source's
/// tiles have, tile for tile in the region's order, each resource's tiles as [`Tiles`] finds them.
unsafe extern "system" fn copy_tile_mappings(
    p: This,
    dst: *mut c_void,
    dst_start: *const D3D12_TILED_RESOURCE_COORDINATE,
    src: *mut c_void,
    src_start: *const D3D12_TILED_RESOURCE_COORDINATE,
    size: *const D3D12_TILE_REGION_SIZE,
    _flags: u32,
) -> Hresult {
    const SITE: &str = "ID3D12CommandQueue::CopyTileMappings";
    let _scope = owner_scope(Owner::GpuObjects);
    let fail = |hr: Hresult, why: String| failures::failed(hr, SITE, || why);
    // SAFETY: the title's resource pointers.
    let (Some(d), Some(s)) = (unsafe { downcast::<super::resource::Resource>(dst) }, unsafe { downcast::<super::resource::Resource>(src) })
    else {
        return fail(E_INVALIDARG, format!("{dst:?} or {src:?} isn't one of the Core's resources"));
    };
    let (dt, st) = match (Tiles::of(&d.inner), Tiles::of(&s.inner)) {
        (Ok(dt), Ok(st)) => (dt, st),
        (Err((hr, why)), _) | (_, Err((hr, why))) => return fail(hr, why),
    };
    // SAFETY: the title's coordinates and size, or null.
    let (ds, ss, size) = unsafe { (dst_start.as_ref(), src_start.as_ref(), size.as_ref()) };
    let (Some(ds), Some(ss), Some(size)) = (ds, ss, size) else { return fail(E_INVALIDARG, "a null coordinate or size".into()) };
    let (to, from) = match (dt.region(Some(*ds), Some(*size), false), st.region(Some(*ss), Some(*size), false)) {
        (Ok(to), Ok(from)) => (to, from),
        (Err(why), _) => return fail(E_INVALIDARG, format!("destination: {why}")),
        (_, Err(why)) => return fail(E_INVALIDARG, format!("source: {why}")),
    };
    let mut remaps: Vec<Remap> = Vec::new();
    for (t, f) in to.iter().zip(&from) {
        push_page(&mut remaps, d.inner.address + t, pages::Source::Run(s.inner.address + f));
    }
    apply_remaps(this(p), SITE, remaps)
}

/// The title's `count` ranges at `ranges`.
///
/// # Safety
/// `ranges` is null or points at `count` ranges.
unsafe fn ranges(ranges: *const Range, count: u32) -> Option<Vec<Range>> {
    if count == 0 {
        return Some(Vec::new());
    }
    if ranges.is_null() {
        return None;
    }
    // SAFETY: the caller's.
    Some((0..count as usize).map(|i| unsafe { ranges.add(i).read_unaligned() }).collect())
}

/// `CopyPageMappingsX(destination, range count, ranges, pool, pool pages, flags)`: one batch.
unsafe extern "system" fn copy_page_mappings(
    p: This,
    at: u64,
    count: u32,
    ranges_at: *const Range,
    pool: u64,
    pool_pages: u32,
    _flags: u32,
) -> Hresult {
    const SITE: &str = "ID3D12CommandQueue::CopyPageMappingsX";
    let _scope = owner_scope(Owner::GpuObjects);
    // SAFETY: the title's ranges.
    let Some(r) = (unsafe { ranges(ranges_at, count) }) else {
        return failures::failed(E_INVALIDARG, SITE, || format!("{count} ranges at null"));
    };
    remap(this(p), SITE, &[(at, r)], pool, pool_pages.into())
}

/// `ClearPageMappingsX(destination, pages, flags)`: unmaps the pages.
unsafe extern "system" fn clear_page_mappings(p: This, at: u64, count: u32, _flags: u32) -> Hresult {
    let _scope = owner_scope(Owner::GpuObjects);
    remap(this(p), "ID3D12CommandQueue::ClearPageMappingsX", &[(at, vec![Range { kind: 2, start: 0, count }])], 0, 0)
}

/// `CopyPageMappingsBatchX(batch count, batches, pool, pool pages, flags)`.
unsafe extern "system" fn copy_page_mappings_batch(
    p: This,
    count: u32,
    batches: *const pages::Batch,
    pool: u64,
    pool_pages: u32,
    _flags: u32,
) -> Hresult {
    const SITE: &str = "ID3D12CommandQueue::CopyPageMappingsBatchX";
    let _scope = owner_scope(Owner::GpuObjects);
    if count != 0 && batches.is_null() {
        return failures::failed(E_INVALIDARG, SITE, || format!("{count} batches at null"));
    }
    let mut all = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        // SAFETY: the title's `count` batches, checked non-null above.
        let b = unsafe { batches.add(i).read_unaligned() };
        // SAFETY: the batch's ranges.
        let Some(r) = (unsafe { ranges(b.ranges, b.count) }) else {
            return failures::failed(E_INVALIDARG, SITE, || format!("batch {i}: {} ranges at null", b.count));
        };
        all.push((b.at, r));
    }
    remap(this(p), SITE, &all, pool, pool_pages.into())
}

unsafe extern "system" fn set_marker(p: This, metadata: u32, data: *const c_void, size: u32) {
    this(p).send(Op::Marker(metadata, payload(data, size)));
}

unsafe extern "system" fn begin_event(p: This, metadata: u32, data: *const c_void, size: u32) {
    this(p).send(Op::Event(metadata, payload(data, size)));
}

unsafe extern "system" fn end_event(p: This) {
    this(p).send(Op::EndEvent);
}

unsafe extern "system" fn insert_gpu_marker(_: This, _kind: u8, _data: *const c_void, _size: u32) {}

unsafe extern "system" fn insert_timing_marker(_: This, _kind: u8) {}

fn host_fence(fence: *mut c_void) -> Option<ID3D12Fence> {
    // SAFETY: the title's fence pointer.
    unsafe { downcast::<Fence>(fence) }.map(|f| f.inner.host.clone())
}

unsafe extern "system" fn signal(p: This, fence: *mut c_void, value: u64) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: the title's fence pointer.
        let Some(f) = (unsafe { downcast::<Fence>(fence) }) else { return E_INVALIDARG };
        super::activity::add(super::activity::Count::QueueSignal, 1);
        this(p).send(Op::Signal(f.inner.host.clone(), value));
        f.inner.signalled(value);
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12CommandQueue::Signal", || format!("p = {:?}, fence = {:?}, value = {:?}", p, fence, value))
}

/// `Signal2X(fence, value, bottom of pipe, top of pipe)`: the sync parameters name caches to flush
/// and when; a host signal comes after all the queue's work, its writes visible.
unsafe extern "system" fn signal_2x(p: This, fence: *mut c_void, value: u64, _bottom: *const c_void, _top: *const c_void) -> Hresult {
    // SAFETY: Signal's arguments, passed on.
    unsafe { signal(p, fence, value) }
}

/// `SignalX(fence, value, flush)`: the console's cache flushes before the signal are what a host
/// signal does anyway (the queue's writes are visible to whoever sees the value).
unsafe extern "system" fn signal_x(p: This, fence: *mut c_void, value: u64, _flush: u32) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: same shape for the first three arguments.
        unsafe { signal(p, fence, value) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12CommandQueue::SignalX", || {
        format!("p = {:?}, fence = {:?}, value = {:?}, flush = {:?}", p, fence, value, _flush)
    })
}

unsafe extern "system" fn wait(p: This, fence: *mut c_void, value: u64) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        let Some(f) = host_fence(fence) else { return E_INVALIDARG };
        super::activity::add(super::activity::Count::QueueWait, 1);
        this(p).send(Op::Wait(f, value));
        S_OK
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12CommandQueue::Wait", || format!("p = {:?}, fence = {:?}, value = {:?}", p, fence, value))
}

/// `WaitX(fence, value, sync)`: the sync parameters name caches to invalidate after the wait,
/// which the host's wait leaves coherent.
unsafe extern "system" fn wait_x(p: This, fence: *mut c_void, value: u64, _sync: *mut c_void) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        // SAFETY: same shape for the first three arguments.
        unsafe { wait(p, fence, value) }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12CommandQueue::WaitX", || {
        format!("p = {:?}, fence = {:?}, value = {:?}, sync = {:?}", p, fence, value, _sync)
    })
}

unsafe extern "system" fn timestamp_frequency(p: This, out: *mut u64) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        if out.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: a valid host queue; the title's out pointer.
        match unsafe { this(p).host.GetTimestampFrequency() } {
            Ok(f) => {
                // SAFETY: checked above.
                unsafe { *out = f };
                S_OK
            }
            Err(e) => e.code().0,
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12CommandQueue::GetTimestampFrequency", || format!("p = {:?}, out = {:?}", p, out))
}

unsafe extern "system" fn clock_calibration(p: This, gpu: *mut u64, cpu: *mut u64) -> Hresult {
    #[allow(clippy::redundant_closure_call)]
    let hr: Hresult = (move || -> Hresult {
        if gpu.is_null() || cpu.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: a valid host queue and the title's out pointers.
        match unsafe { this(p).host.GetClockCalibration(gpu, cpu) } {
            Ok(()) => S_OK,
            Err(e) => e.code().0,
        }
    })();
    // SAFETY: the title's inputs, read only to describe a failure.
    super::failures::failed(hr, "ID3D12CommandQueue::GetClockCalibration", || format!("p = {:?}, gpu = {:?}, cpu = {:?}", p, gpu, cpu))
}

/// `KickoffX` on the queue: every list executed on it while open sends what it has recorded.
unsafe extern "system" fn kickoff(p: This) {
    let streaming = this(p).streaming.lock().unwrap_or_else(|e| e.into_inner());
    for u in streaming.iter() {
        // SAFETY: the queue holds a reference to each.
        if let Some(r) = unsafe { recorder(u.as_raw()) } {
            r.kickoff();
        }
    }
}

unsafe extern "system" fn get_desc(p: This, out: *mut QueueDesc) {
    if !out.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *out = this(p).desc };
    }
}
