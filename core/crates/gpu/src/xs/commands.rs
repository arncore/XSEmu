//! The list commands of Phase 5: barriers, render target and depth clears, and copies, on both
//! list classes. Each translates the console's arguments (its resource objects, its state values,
//! its view records) and records the host command on the title's thread.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::allocator::Kind;
use super::com::{Com, E_INVALIDARG, E_NOTIMPL, downcast};
use super::descriptors::{DSV, RTV, host_view};
use super::failures;
use super::fill::Transition;
use super::labels::Wait;
use super::list::{DmaList, GraphicsList, List, Recorder};
use super::pageables::QueryHeap;
use super::resource::{Chunk, Resource, buffer_at};
use super::states;
use xsemu_telemetry::Owner;
use xsemu_telemetry::alloc::owner_scope;

pub(super) fn rec<'a, T: List>(p: *mut Com<T>) -> &'a Recorder {
    // SAFETY: the table only reaches these functions through our lists of class `T`.
    unsafe { (*p).inner.rec() }
}

/// The host resource behind a title's resource pointer, borrowed for one recorded command (the
/// title keeps its resources alive until the GPU is done with them); none for a buffer whose bytes are several host
/// buffers ([`Resource::whole`]).
fn host<'a>(raw: *mut c_void) -> Option<&'a ID3D12Resource> {
    resource(raw).filter(|r| r.whole()).map(Resource::barrier_host)
}

/// As [`host`], the resource's own host resource, placed now if it had none; none (any resource) when the host refused
/// to place it.
fn own_host<'a>(raw: *mut c_void) -> Option<&'a ID3D12Resource> {
    resource(raw).filter(|r| r.whole()).and_then(|r| r.own(r.host_state_now()))
}

/// The title's resource behind a pointer.
pub(super) fn resource<'a>(raw: *mut c_void) -> Option<&'a Resource> {
    // SAFETY: the title's resource pointer.
    unsafe { downcast::<Resource>(raw) }.map(|r| &r.inner)
}

/// Every host resource behind a title's resource pointer: one, or one per run of a buffer on title
/// memory mapped out of order.
pub(super) fn hosts(raw: *mut c_void) -> Vec<ID3D12Resource> {
    resource(raw).map(Resource::hosts).unwrap_or_default()
}

/// Bytes `[dst_at, dst_at + bytes)` of `dst` from `[src_at, ..)` of `src` as host buffer copies,
/// split wherever either side moves to another host buffer.
fn buffer_copies(
    dst: &Resource,
    dst_at: u64,
    src: &Resource,
    src_at: u64,
    bytes: u64,
) -> Vec<(ID3D12Resource, u64, ID3D12Resource, u64, u64)> {
    let _scope = owner_scope(Owner::GpuObjects);
    let mut out = Vec::new();
    let mut done = 0;
    for (d, d_off, d_len) in dst.pieces(dst_at, bytes) {
        let mut taken = 0;
        while taken < d_len {
            let Some((s, s_off, s_len)) = src.pieces(src_at + done, d_len - taken).into_iter().next() else { return out };
            let n = s_len.min(d_len - taken);
            out.push((d.clone(), d_off + taken, s, s_off, n));
            taken += n;
            done += n;
        }
    }
    out
}

/// An interface pointer copied without a reference, for a struct the host only reads.
pub(super) fn borrow(r: &ID3D12Resource) -> ManuallyDrop<Option<ID3D12Resource>> {
    // SAFETY: a bitwise copy that is never dropped.
    ManuallyDrop::new(Some(unsafe { std::mem::transmute_copy(r) }))
}

/// The console's barrier: the PC's 32-byte layout, its resources the console's objects. After the
/// type and flags comes a union: a transition (resource, subresource u32 at +16, states at +20 and
/// +24), an aliasing pair (resources at +8 and +16) or a UAV barrier (resource at +8).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Barrier {
    pub kind: u32,
    pub flags: u32,
    pub a: *mut c_void,
    pub b: u64,
    pub c: u64,
}

const _: () = assert!(size_of::<Barrier>() == 32);

impl Barrier {
    pub fn transition(resource: *mut c_void, subresource: u32, before: u32, after: u32) -> Barrier {
        Barrier { kind: 0, flags: 0, a: resource, b: u64::from(subresource) | u64::from(before) << 32, c: u64::from(after) }
    }

    fn subresource(&self) -> u32 {
        self.b as u32
    }

    fn before(&self) -> u32 {
        (self.b >> 32) as u32
    }

    fn after(&self) -> u32 {
        self.c as u32
    }
}

/// How console states map to `r`'s host states: [`states::host_buffer_state`] for a buffer shaders write,
/// [`states::host_state_without_uav`] for a resource the host made without unordered access, else
/// [`states::host_state`].
fn host_states(r: Option<&Resource>) -> fn(u32) -> u32 {
    match r {
        Some(r) if r.shader_writable() => states::host_buffer_state,
        Some(r) if !r.takes_uav() => states::host_state_without_uav,
        _ => states::host_state,
    }
}

/// The host's side of the title's barriers, in the title's order: runs of barriers, and between them the copies
/// between depth targets and their shadows that transitions into and out of unordered access take
/// ([`shadow_transition`]).
#[derive(Default)]
pub(super) struct HostBarriers {
    steps: Vec<Step>,
}

enum Step {
    Barriers(Vec<D3D12_RESOURCE_BARRIER>),
    Copy(ShadowCopy),
}

/// A copy between a depth target and its shadow: one subresource, or all of them.
struct ShadowCopy {
    to: ID3D12Resource,
    from: ID3D12Resource,
    subresource: Option<u32>,
}

impl HostBarriers {
    pub(super) fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Adds a barrier after everything so far.
    fn push(&mut self, b: D3D12_RESOURCE_BARRIER) {
        match self.steps.last_mut() {
            Some(Step::Barriers(run)) => run.push(b),
            _ => self.steps.push(Step::Barriers(vec![b])),
        }
    }

    /// The barriers before any copy.
    #[cfg(test)]
    pub(super) fn first(&self) -> &[D3D12_RESOURCE_BARRIER] {
        match self.steps.first() {
            Some(Step::Barriers(run)) => run,
            _ => &[],
        }
    }

    /// [`for_queue`] on each run of barriers.
    pub(super) fn for_queue(&mut self, kind: Kind) {
        for step in &mut self.steps {
            if let Step::Barriers(run) = step {
                for_queue(kind, run);
            }
        }
    }

    /// Every host barrier, in order, and the resources the steps copy between, for `gpu.frame_diag`.
    pub(super) fn all(&self) -> (Vec<&D3D12_RESOURCE_BARRIER>, Vec<usize>) {
        let mut barriers = Vec::new();
        let mut copied = Vec::new();
        for s in &self.steps {
            match s {
                Step::Barriers(run) => barriers.extend(run.iter()),
                Step::Copy(c) => copied.extend([c.to.as_raw() as usize, c.from.as_raw() as usize]),
            }
        }
        (barriers, copied)
    }

    /// What `gpu.time_calls` times them as: barriers, or barriers with a depth target's shadow copies.
    pub(super) fn work(&self) -> super::call_times::Kind {
        match self.steps.iter().any(|s| matches!(s, Step::Copy(_))) {
            true => super::call_times::Kind::Shadow,
            false => super::call_times::Kind::Barriers,
        }
    }

    /// Records them on `l`, then under `gpu.frame_diag` copies each texture they move out of a write state, for the
    /// list `rec`.
    pub(super) fn record_for(&self, l: &ID3D12GraphicsCommandList, rec: &super::list::Recorder) {
        self.record(l);
        if super::frame_diag::recording() {
            let (barriers, copied) = self.all();
            super::frame_diag::after_barriers(&rec.device().inner.gpu.device, l, rec as *const _ as usize, &barriers, &copied);
        }
    }

    /// Records them on `l`, in order.
    pub(super) fn record(&self, l: &ID3D12GraphicsCommandList) {
        for step in &self.steps {
            match step {
                Step::Barriers(run) if run.is_empty() => {}
                // SAFETY: barriers on live host resources.
                Step::Barriers(run) => unsafe { l.ResourceBarrier(run) },
                Step::Copy(c) => match c.subresource {
                    // SAFETY: a whole-resource copy between a depth target and its shadow, of one format and size.
                    None => unsafe { l.CopyResource(&c.to, &c.from) },
                    Some(sub) => {
                        let at = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                            pResource: borrow(r),
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
                        };
                        // SAFETY: one whole subresource between a depth target and its shadow, of one format and size.
                        unsafe { l.CopyTextureRegion(&at(&c.to), 0, 0, 0, &at(&c.from), None) };
                    }
                },
            }
        }
    }
}

/// A transition of `subresource` of `r` from `before` to `after`, none when they are the same.
fn transition(r: &ID3D12Resource, subresource: u32, before: u32, after: u32) -> Option<D3D12_RESOURCE_BARRIER> {
    (before != after).then(|| D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: borrow(r),
                Subresource: subresource,
                StateBefore: D3D12_RESOURCE_STATES(before as i32),
                StateAfter: D3D12_RESOURCE_STATES(after as i32),
            }),
        },
    })
}

/// A depth target shaders also write ([`Resource::depth_shadowed`]) moving into or out of unordered access, where its
/// shadow holds what shaders write: into it, the depth is copied to the shadow; out of it, the shadow back to the
/// depth, which waits in a copy state meanwhile. False, for the plain transition, when it has no shadow to leave or
/// the host refused the one it would enter.
fn shadow_transition(r: &Resource, b: &Barrier, out: &mut HostBarriers) -> bool {
    const UAV: u32 = D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32;
    const SOURCE: u32 = D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32;
    const DEST: u32 = D3D12_RESOURCE_STATE_COPY_DEST.0 as u32;
    let entering = b.after() & UAV != 0;
    let shadow = if entering { r.make_shadow() } else { r.shadow() };
    let Some(shadow) = shadow.cloned() else { return false };
    let (before, after) = (states::host_state_without_uav(b.before()), states::host_state_without_uav(b.after()));
    let sub = b.subresource();
    let (depth_copy, shadow_copy) = if entering { (SOURCE, DEST) } else { (DEST, SOURCE) };
    let all = sub == D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    let (to, from) = if entering { (shadow.clone(), r.host().clone()) } else { (r.host().clone(), shadow.clone()) };
    transition(r.host(), sub, before, depth_copy).into_iter().chain(transition(&shadow, sub, UAV, shadow_copy)).for_each(|b| out.push(b));
    out.steps.push(Step::Copy(ShadowCopy { to, from, subresource: (!all).then_some(sub) }));
    transition(&shadow, sub, shadow_copy, UAV).into_iter().chain(transition(r.host(), sub, depth_copy, after)).for_each(|b| out.push(b));
    let layers = if all { u64::from(r.desc.DepthOrArraySize) } else { 1 };
    super::activity::add(super::activity::Count::ShadowCopies, 1);
    super::activity::add(super::activity::Count::ShadowBytes, r.desc.Width * u64::from(r.desc.Height) * layers * r.host_format_bytes());
    true
}

pub(super) fn barriers(count: u32, list: *const Barrier) -> HostBarriers {
    let _scope = owner_scope(Owner::GpuObjects);
    let mut out = HostBarriers::default();
    if list.is_null() {
        return out;
    }
    // SAFETY: the title's array of `count` barriers.
    let list = unsafe { std::slice::from_raw_parts(list, count as usize) };
    for b in list {
        let flags = D3D12_RESOURCE_BARRIER_FLAGS(states::host_barrier_flags(b.flags) as i32);
        let anon = match D3D12_RESOURCE_BARRIER_TYPE(b.kind as i32) {
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
                if let Some(r) = resource(b.a) {
                    let map = host_states(Some(r));
                    let changes = r.shared().is_some() && map(b.before()) != map(b.after());
                    let refused = changes && r.own(D3D12_RESOURCE_STATES(map(b.before()) as i32)).is_none();
                    r.states.set(b.subresource(), b.after());
                    if refused {
                        // With no buffer of its own to transition, the transition orders all work, as a sync point does.
                        out.push(D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: ManuallyDrop::new(None) }),
                            },
                        });
                        out.push(D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                                    pResourceBefore: ManuallyDrop::new(None),
                                    pResourceAfter: ManuallyDrop::new(None),
                                }),
                            },
                        });
                        continue;
                    }
                }
                const UAV: u32 = D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32;
                if let Some(r) = resource(b.a).filter(|r| r.depth_shadowed())
                    && (b.before() & UAV != 0) != (b.after() & UAV != 0)
                {
                    // A split transition's copies go at its end, as one whole transition.
                    if flags.contains(D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY) || shadow_transition(r, b, &mut out) {
                        continue;
                    }
                }
                let r = resource(b.a);
                let writable = r.is_some_and(Resource::shader_writable);
                let map = host_states(r);
                let (before, after) = (map(b.before()), map(b.after()));
                if writable && states::shared_with_fixed_function(b.after()) {
                    failures::failed(
                        E_NOTIMPL,
                        "ID3D12GraphicsCommandList::ResourceBarrier (a writable buffer read by shaders and fixed-function units in one state)",
                        || format!("state {:#x}, kept as {after:#x}", b.after()),
                    );
                }
                if before == after {
                    // Two shader uses the host holds as one state still order the title's work: the second waits
                    // for the first's writes. The end of a split barrier stands for the whole.
                    let begin_only = flags.contains(D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY);
                    if writable && before == D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32 && b.before() != b.after() && !begin_only {
                        for r in hosts(b.a) {
                            let anon =
                                D3D12_RESOURCE_BARRIER_0 { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: borrow(&r) }) };
                            out.push(D3D12_RESOURCE_BARRIER {
                                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                                Anonymous: anon,
                            });
                        }
                    }
                    continue;
                }
                for r in hosts(b.a) {
                    let anon = D3D12_RESOURCE_BARRIER_0 {
                        Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                            pResource: borrow(&r),
                            Subresource: b.subresource(),
                            StateBefore: D3D12_RESOURCE_STATES(before as i32),
                            StateAfter: D3D12_RESOURCE_STATES(after as i32),
                        }),
                    };
                    out.push(D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE(b.kind as i32), Flags: flags, Anonymous: anon });
                }
                continue;
            }
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => D3D12_RESOURCE_BARRIER_0 {
                Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: own_host(b.a).map(borrow).unwrap_or_default(),
                    pResourceAfter: own_host(b.b as *mut c_void).map(borrow).unwrap_or_default(),
                }),
            },
            // A resource the host made without unordered access has no unordered accesses to order.
            // A resource the host made without unordered access has no unordered accesses to order, but its shadow's.
            D3D12_RESOURCE_BARRIER_TYPE_UAV if resource(b.a).is_some_and(|r| !r.takes_uav()) => {
                let Some(shadow) = resource(b.a).and_then(Resource::shadow) else { continue };
                D3D12_RESOURCE_BARRIER_0 { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: borrow(shadow) }) }
            }
            D3D12_RESOURCE_BARRIER_TYPE_UAV if resource(b.a).is_some_and(|r| !r.whole()) => {
                for r in hosts(b.a) {
                    let anon = D3D12_RESOURCE_BARRIER_0 { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: borrow(&r) }) };
                    out.push(D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE(b.kind as i32), Flags: flags, Anonymous: anon });
                }
                continue;
            }
            D3D12_RESOURCE_BARRIER_TYPE_UAV => D3D12_RESOURCE_BARRIER_0 {
                UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: host(b.a).map(borrow).unwrap_or_default() }),
            },
            _ => continue,
        };
        out.push(D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE(b.kind as i32), Flags: flags, Anonymous: anon });
    }
    out
}

/// The transitions among `list` that end on a texture filled from title memory, for its
/// [`Tracked`](super::fill::Tracked) state once the list is submitted.
pub(super) fn filled_transitions(count: u32, list: *const Barrier) -> Vec<Transition> {
    if list.is_null() {
        return Vec::new();
    }
    // SAFETY: the title's array of `count` barriers.
    let list = unsafe { std::slice::from_raw_parts(list, count as usize) };
    let ends = list.iter().filter(|b| {
        D3D12_RESOURCE_BARRIER_TYPE(b.kind as i32) == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION
            && !D3D12_RESOURCE_BARRIER_FLAGS(states::host_barrier_flags(b.flags) as i32).contains(D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY)
    });
    ends.filter_map(|b| {
        let r = resource(b.a).filter(|r| r.fill.is_some())?;
        let after = D3D12_RESOURCE_STATES(host_states(Some(r))(b.after()) as i32);
        Some(Transition { raw: b.a as u64, serial: r.serial, subresource: b.subresource(), after })
    })
    .collect()
}

/// The host states a compute list may name in a barrier (`D3D12_RESOURCE_STATES`): common, vertex and constant
/// buffer, unordered access, non-pixel shader resource, indirect argument, copy destination and source, and
/// acceleration structure.
const COMPUTE_STATES: i32 = 0x1 | 0x8 | 0x40 | 0x200 | 0x400 | 0x800 | 0x40_0000;

/// The host states a copy list may name: common, copy destination and source.
const COPY_STATES: i32 = 0x400 | 0x800;

/// Fits `barriers` to the host queue a list of `kind` runs on, whose runtime fails the list's `Close` for a state it
/// can't reach. The console's compute and DMA queues take the direct queue's states; on the host, a compute list's
/// pixel-shader read becomes the non-pixel read it can do, and other states a queue can't reach are left out, along
/// with a transition left with nothing to change. A direct list's barriers stay as they are.
pub(super) fn for_queue(kind: Kind, barriers: &mut Vec<D3D12_RESOURCE_BARRIER>) {
    if kind == Kind::Direct {
        return;
    }
    barriers.retain_mut(|b| {
        if b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
            return true;
        }
        // SAFETY: a transition barrier's union member.
        let t = unsafe { &mut *b.Anonymous.Transition };
        (t.StateBefore, t.StateAfter) = (queue_state(kind, t.StateBefore), queue_state(kind, t.StateAfter));
        t.StateBefore != t.StateAfter
    });
}

/// The host state `s` as a list of `kind` names it ([`for_queue`]).
pub(super) fn queue_state(kind: Kind, s: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_STATES {
    match kind {
        Kind::Direct => s,
        Kind::Compute => {
            let read = if s.0 & 0x80 != 0 { 0x40 } else { 0 };
            D3D12_RESOURCE_STATES((s.0 | read) & COMPUTE_STATES)
        }
        Kind::Dma => D3D12_RESOURCE_STATES(s.0 & COPY_STATES),
    }
}

/// The host state each buffer a transition of `list` names is left in on a list of `kind`, by its pointer and serial:
/// what the recording list knows of them, since other lists recording at once move the states the resources keep.
pub(super) fn buffer_states(kind: Kind, count: u32, list: *const Barrier) -> Vec<((u64, u64), D3D12_RESOURCE_STATES)> {
    if list.is_null() {
        return Vec::new();
    }
    // SAFETY: the title's array of `count` barriers.
    let list = unsafe { std::slice::from_raw_parts(list, count as usize) };
    let ends = list.iter().filter(|b| {
        D3D12_RESOURCE_BARRIER_TYPE(b.kind as i32) == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION
            && !D3D12_RESOURCE_BARRIER_FLAGS(states::host_barrier_flags(b.flags) as i32).contains(D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY)
    });
    ends.filter_map(|b| {
        let r = resource(b.a).filter(|r| r.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)?;
        Some(((b.a as u64, r.serial), queue_state(kind, D3D12_RESOURCE_STATES(host_states(Some(r))(b.after()) as i32))))
    })
    .collect()
}

/// `ResourceBarrier` returns the console's "barrier actions" (u64): none to report.
pub(super) unsafe extern "system" fn resource_barrier<T: List>(p: *mut Com<T>, count: u32, list: *const Barrier) -> u64 {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Barrier);
    let _scope = owner_scope(Owner::GpuObjects);
    let mut b = barriers(count, list);
    b.for_queue(rec(p).kind);
    if !b.is_empty() {
        rec(p).record_as(b.work(), |l| b.record_for(l, rec(p)));
        rec(p).transitions(filled_transitions(count, list));
        rec(p).note_buffer_states(buffer_states(rec(p).kind, count, list));
    }
    0
}

fn rects<'a>(count: u32, rects: *const RECT) -> &'a [RECT] {
    if rects.is_null() || count == 0 {
        &[]
    } else {
        // SAFETY: the title's array of `count` rectangles.
        unsafe { std::slice::from_raw_parts(rects, count as usize) }
    }
}

fn unknown_view(what: &str, handle: u64, kind: u32) {
    // SAFETY: the handle the title passed, already read once by `host_view`.
    if unsafe { super::descriptors::ViewRecord::read(handle, kind) }.is_some_and(|r| r.is_null()) {
        return;
    }
    eprintln!("xsemu-core: d3d12_xs: {what} on a descriptor at {handle:#x} that holds no live view; skipped");
}

pub(super) unsafe extern "system" fn clear_rtv(
    p: *mut Com<GraphicsList>,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    list: *const RECT,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Clear);
    // SAFETY: a render target view descriptor in title memory.
    let Some((r, h)) = (unsafe { host_view(handle, RTV) }) else { return unknown_view("ClearRenderTargetView", handle, RTV) };
    // SAFETY: the title's colour.
    let mut color = unsafe { color.as_ref() }.copied().unwrap_or_default();
    if super::resource::rendered_as(&r.inner.desc).is_some() && crate::formats::dxgi::stored_without_alpha(r.inner.desc.Format.0 as u32) {
        color[3] = 1.0;
    }
    let rects = rects(count, list);
    super::frame_diag::clear(rec(p) as *const _ as usize, "render target", r.inner.host().as_raw() as usize, color);
    // SAFETY: a live host view.
    rec(p)
        .record_as(super::call_times::Kind::Clear, |l| unsafe { l.ClearRenderTargetView(h, &color, (!rects.is_empty()).then_some(rects)) });
}

/// The host views of a UAV clear: the console slot at `gpu` in the list's heap, holding the descriptor the title
/// wrote at `cpu`, read from those bytes. `None`, with the clear named once, when it names nothing the
/// host can write.
fn clear_views(p: *mut Com<GraphicsList>, what: &'static str, gpu: u64, cpu: u64) -> Option<super::heaps::ClearViews> {
    let device = rec(p).device();
    let read = || {
        // SAFETY: a readable 32-byte console descriptor.
        super::fill::readable(cpu, 32).then(|| unsafe { std::ptr::read_unaligned(cpu as *const [u32; 8]) })
    };
    let inner = &device.inner;
    let views = inner.bindless.clear_views(gpu, read, |a, bytes| {
        let _placing = super::resource::placing();
        inner.chunks.target_at(&inner.gpu.device, &inner.bindless, a, bytes)
    });
    if views.is_none() {
        failures::failed(E_NOTIMPL, what, || format!("view at {gpu:#x} (CPU {cpu:#x}) names nothing the host can write; skipped"));
    }
    views
}

/// `ClearUnorderedAccessViewUint`, on the host's view of the same memory.
unsafe extern "system" fn clear_uav_uint(
    p: *mut Com<GraphicsList>,
    gpu: u64,
    cpu: u64,
    _resource: *mut c_void,
    values: *const [u32; 4],
    count: u32,
    list: *const RECT,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Clear);
    let Some(v) = clear_views(p, "ClearUnorderedAccessViewUint", gpu, cpu) else { return };
    // SAFETY: the title's four values.
    let values = unsafe { values.as_ref() }.copied().unwrap_or_default();
    let rects = rects(count, list);
    let bindless = &rec(p).device().inner.bindless;
    // SAFETY: live host views in our heaps, the shader-visible one set on the list first.
    let recorded = rec(p).record_clear(&v, |l| unsafe {
        l.SetDescriptorHeaps(&[Some(bindless.heap.clone()), Some(bindless.sampler_heap.clone())]);
        bindless.with_clear_view(&v, |cpu| l.ClearUnorderedAccessViewUint(v.gpu, cpu, &v.resource, &values, rects))
    });
    if !recorded {
        failures::failed(E_NOTIMPL, "ClearUnorderedAccessViewUint", || format!("view at {gpu:#x}: no recording list; skipped"));
    }
    rec(p).probe("ClearUnorderedAccessViewUint");
}

/// `ClearUnorderedAccessViewFloat`, as [`clear_uav_uint`].
unsafe extern "system" fn clear_uav_float(
    p: *mut Com<GraphicsList>,
    gpu: u64,
    cpu: u64,
    _resource: *mut c_void,
    values: *const [f32; 4],
    count: u32,
    list: *const RECT,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Clear);
    let Some(v) = clear_views(p, "ClearUnorderedAccessViewFloat", gpu, cpu) else { return };
    // SAFETY: the title's four values.
    let values = unsafe { values.as_ref() }.copied().unwrap_or_default();
    let rects = rects(count, list);
    let bindless = &rec(p).device().inner.bindless;
    // SAFETY: as above.
    let recorded = rec(p).record_clear(&v, |l| unsafe {
        l.SetDescriptorHeaps(&[Some(bindless.heap.clone()), Some(bindless.sampler_heap.clone())]);
        bindless.with_clear_view(&v, |cpu| l.ClearUnorderedAccessViewFloat(v.gpu, cpu, &v.resource, &values, rects))
    });
    if !recorded {
        failures::failed(E_NOTIMPL, "ClearUnorderedAccessViewFloat", || format!("view at {gpu:#x}: no recording list; skipped"));
    }
    rec(p).probe("ClearUnorderedAccessViewFloat");
}

pub(super) unsafe extern "system" fn clear_dsv(
    p: *mut Com<GraphicsList>,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    list: *const RECT,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Clear);
    // SAFETY: a depth view descriptor in title memory.
    let Some((r, h)) = (unsafe { host_view(handle, DSV) }) else { return unknown_view("ClearDepthStencilView", handle, DSV) };
    super::frame_diag::clear(
        rec(p) as *const _ as usize,
        "depth",
        r.inner.host().as_raw() as usize,
        [depth, f32::from(stencil), flags as f32, 0.0],
    );
    let rects = rects(count, list);
    // SAFETY: a live host view.
    rec(p).record_as(super::call_times::Kind::Clear, |l| unsafe {
        l.ClearDepthStencilView(h, D3D12_CLEAR_FLAGS(flags as i32), depth, stencil, (!rects.is_empty()).then_some(rects))
    });
}

unsafe extern "system" fn copy_buffer_region<T: List>(
    p: *mut Com<T>,
    dst: *mut c_void,
    dst_offset: u64,
    src: *mut c_void,
    src_offset: u64,
    bytes: u64,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    let (Some(d), Some(s)) = (resource(dst), resource(src)) else { return };
    let copies = buffer_copies(d, dst_offset, s, src_offset, bytes);
    rec(p).record_as(super::call_times::Kind::Copy, |l| {
        for (d, d_at, s, s_at, n) in &copies {
            // SAFETY: live host buffers.
            unsafe { l.CopyBufferRegion(d, *d_at, s, *s_at, *n) };
        }
    });
    rec(p).probe("CopyBufferRegion");
}

/// `CopyTiles(tiled resource, start, size, buffer, buffer offset, flags)`: a reserved resource's tiles copied to or
/// from a buffer, 64 KiB a tile in the region's order, with the buffer's bytes in a row. `flags` says which way:
/// `LINEAR_BUFFER_TO_SWIZZLED_TILED_RESOURCE` (1) or `SWIZZLED_TILED_RESOURCE_TO_LINEAR_BUFFER` (2), exactly one of
/// them; `NO_HAZARD` (4) is a hint. A reserved buffer's tiles are its own bytes, so the copy is a buffer copy. A
/// texture's tiles are pages of title memory the fill reads its texels from, which a GPU copy into them would pass
/// by, so a texture fails by name.
unsafe extern "system" fn copy_tiles<T: List>(
    p: *mut Com<T>,
    tiled: *mut c_void,
    start: *const D3D12_TILED_RESOURCE_COORDINATE,
    size: *const D3D12_TILE_REGION_SIZE,
    buffer: *mut c_void,
    offset: u64,
    flags: u32,
) {
    const SITE: &str = "ID3D12GraphicsCommandList::CopyTiles";
    const TO_TILES: u32 = 1;
    const TO_BUFFER: u32 = 2;
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    let fail = |hr: i32, why: String| {
        failures::failed(hr, SITE, || why);
    };
    let (Some(t), Some(b)) = (resource(tiled), resource(buffer)) else {
        return fail(E_INVALIDARG, format!("{tiled:?} or {buffer:?} isn't one of the Core's resources"));
    };
    let tiles = match super::queue::Tiles::of(t) {
        Ok(tiles) => tiles,
        Err((hr, why)) => return fail(hr, why),
    };
    if tiles.is_texture() {
        return fail(E_NOTIMPL, format!("a texture at {:#x}: its tiles are title memory the fill reads", t.address));
    }
    if b.desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
        return fail(E_INVALIDARG, format!("the linear side at {:#x} isn't a buffer", b.address));
    }
    let to_tiles = match flags & (TO_TILES | TO_BUFFER) {
        TO_TILES => true,
        TO_BUFFER => false,
        _ => return fail(E_INVALIDARG, format!("flags {flags:#x}: one direction, not {}", if flags & 3 == 0 { "none" } else { "both" })),
    };
    // SAFETY: the title's coordinate and size, or null.
    let (start, size) = unsafe { (start.as_ref().copied(), size.as_ref().copied()) };
    let Some(size) = size else { return fail(E_INVALIDARG, "a null size".into()) };
    let pages = match tiles.region(start, Some(size), false) {
        Ok(pages) => pages,
        Err(why) => return fail(E_INVALIDARG, why),
    };
    let bytes = pages.len() as u64 * super::pages::PAGE;
    if offset.checked_add(bytes).is_none_or(|end| end > b.desc.Width) {
        return fail(E_INVALIDARG, format!("{bytes:#x} bytes at {offset:#x} run past the buffer's {:#x}", b.desc.Width));
    }
    // A buffer's tiles in a region are its pages in a row.
    let Some(&first) = pages.first() else { return };
    let copies = if to_tiles { buffer_copies(t, first, b, offset, bytes) } else { buffer_copies(b, offset, t, first, bytes) };
    if copies.iter().map(|c| c.4).sum::<u64>() != bytes {
        return fail(E_NOTIMPL, format!("{bytes:#x} bytes of tiles from {first:#x}: some have no page mapped"));
    }
    rec(p).record_as(super::call_times::Kind::Copy, |l| {
        for (d, d_at, s, s_at, n) in &copies {
            // SAFETY: live host buffers.
            unsafe { l.CopyBufferRegion(d, *d_at, s, *s_at, *n) };
        }
    });
    rec(p).probe("CopyTiles");
}

/// `AtomicCopyBufferUINT(dst, dst offset, src, src offset, dependencies, resources, ranges)` and its 64-bit twin:
/// the PC's on `ID3D12GraphicsCommandList1`, on the host buffers the title's bytes are in. The dependent resources are
/// passed as their host resources, with the title's ranges. A word that isn't in one host buffer on either side, or a
/// dependency that isn't one of the Core's resources, fails by name and copies nothing.
#[allow(clippy::too_many_arguments)]
fn atomic_copy(
    p: *mut Com<GraphicsList>,
    site: &'static str,
    width: u64,
    dst: *mut c_void,
    dst_offset: u64,
    src: *mut c_void,
    src_offset: u64,
    dependencies: u32,
    resources: *const *mut c_void,
    ranges: *const D3D12_SUBRESOURCE_RANGE_UINT64,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    let (Some(d), Some(s)) = (resource(dst), resource(src)) else { return };
    let one = |r: &Resource, at: u64| match r.pieces(at, width).as_slice() {
        [(h, off, n)] if *n == width => Some((h.clone(), *off)),
        _ => None,
    };
    let (Some((d_host, d_at)), Some((s_host, s_at))) = (one(d, dst_offset), one(s, src_offset)) else {
        failures::failed(E_NOTIMPL, site, || {
            format!("a word across host buffers: to {:#x}+{dst_offset:#x}, from {:#x}+{src_offset:#x}", d.address, s.address)
        });
        return;
    };
    let n = dependencies as usize;
    let titled: &[*mut c_void] = if n == 0 || resources.is_null() {
        &[]
    } else {
        // SAFETY: the title's `dependencies` resource pointers.
        unsafe { std::slice::from_raw_parts(resources, n) }
    };
    let ranges: Vec<D3D12_SUBRESOURCE_RANGE_UINT64> = if titled.is_empty() || ranges.is_null() {
        Vec::new()
    } else {
        // SAFETY: the title's `dependencies` ranges.
        unsafe { std::slice::from_raw_parts(ranges, n) }.to_vec()
    };
    let Some(hosts) = titled.iter().map(|&r| resource(r).map(|r| r.host().clone())).collect::<Option<Vec<_>>>() else {
        failures::failed(E_INVALIDARG, site, || format!("{n} dependent resources, not all the Core's"));
        return;
    };
    if hosts.len() != ranges.len() {
        failures::failed(E_INVALIDARG, site, || format!("{n} dependent resources without their ranges"));
        return;
    }
    rec(p).record_as(super::call_times::Kind::Copy, |l| match l.cast::<ID3D12GraphicsCommandList1>() {
        Ok(l1) => {
            let deps: Vec<Option<ID3D12Resource>> = hosts.iter().cloned().map(Some).collect();
            let (deps, ranges) = if deps.is_empty() { (None, None) } else { (Some(deps.as_ptr()), Some(ranges.as_ptr())) };
            // SAFETY: live host buffers, and the dependencies and ranges above, `n` of each.
            unsafe {
                if width == 4 {
                    l1.AtomicCopyBufferUINT(
                        &d_host,
                        d_at,
                        &s_host,
                        s_at,
                        hosts.len() as u32,
                        deps.unwrap_or(std::ptr::null()),
                        ranges.unwrap_or(std::ptr::null()),
                    );
                } else {
                    l1.AtomicCopyBufferUINT64(
                        &d_host,
                        d_at,
                        &s_host,
                        s_at,
                        hosts.len() as u32,
                        deps.unwrap_or(std::ptr::null()),
                        ranges.unwrap_or(std::ptr::null()),
                    );
                }
            }
        }
        Err(e) => {
            failures::failed(e.code().0, site, || "the host list has no ID3D12GraphicsCommandList1".into());
        }
    });
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn atomic_copy32(
    p: *mut Com<GraphicsList>,
    dst: *mut c_void,
    dst_offset: u64,
    src: *mut c_void,
    src_offset: u64,
    dependencies: u32,
    resources: *const *mut c_void,
    ranges: *const D3D12_SUBRESOURCE_RANGE_UINT64,
) {
    const SITE: &str = "ID3D12GraphicsCommandList::AtomicCopyBufferUINT";
    atomic_copy(p, SITE, 4, dst, dst_offset, src, src_offset, dependencies, resources, ranges);
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn atomic_copy64(
    p: *mut Com<GraphicsList>,
    dst: *mut c_void,
    dst_offset: u64,
    src: *mut c_void,
    src_offset: u64,
    dependencies: u32,
    resources: *const *mut c_void,
    ranges: *const D3D12_SUBRESOURCE_RANGE_UINT64,
) {
    const SITE: &str = "ID3D12GraphicsCommandList::AtomicCopyBufferUINT64";
    atomic_copy(p, SITE, 8, dst, dst_offset, src, src_offset, dependencies, resources, ranges);
}

/// The console's copy location: the PC's layout, its resource the console's object.
#[repr(C)]
#[derive(Clone, Copy)]
struct Location {
    resource: *mut c_void,
    kind: u32,
    _pad: u32,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

const _: () = assert!(size_of::<Location>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());

fn location(loc: *const Location) -> Option<D3D12_TEXTURE_COPY_LOCATION> {
    // SAFETY: the title's location, or null.
    let l = unsafe { loc.as_ref() }?;
    let res = resource(l.resource)?;
    let (r, anon) = if l.kind == D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX.0 as u32 {
        (res.host().clone(), D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: l.footprint.Offset as u32 })
    } else {
        let need = footprint_bytes(&l.footprint.Footprint);
        let pieces = res.pieces(l.footprint.Offset, need);
        if pieces.len() > 1 {
            failures::failed(E_NOTIMPL, "ID3D12GraphicsCommandList::CopyTextureRegion (a footprint across runs of title memory)", || {
                format!("buffer at {:#x}, footprint at {:#x}, {need:#x} bytes", res.address, l.footprint.Offset)
            });
            return None;
        }
        let (r, at, _) = pieces.into_iter().next()?;
        (r, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: at, ..l.footprint } })
    };
    // The resource (or its run) keeps the host resource alive past this clone, for the recorded command.
    Some(D3D12_TEXTURE_COPY_LOCATION { pResource: borrow(&r), Type: D3D12_TEXTURE_COPY_TYPE(l.kind as i32), Anonymous: anon })
}

/// The bytes a buffer footprint spans: every row of every slice, the last row only as wide as the
/// texture (rows of 4x4 blocks for block-compressed formats).
fn footprint_bytes(f: &D3D12_SUBRESOURCE_FOOTPRINT) -> u64 {
    let block = matches!(f.Format.0, 70..=84 | 94..=99);
    let (rows, columns) = if block { (f.Height.div_ceil(4), f.Width.div_ceil(4)) } else { (f.Height, f.Width) };
    let element = crate::formats::dxgi::format(f.Format.0 as u32).map_or(u64::from(f.RowPitch), |x| u64::from(x.bytes));
    let last = (u64::from(columns) * element).min(u64::from(f.RowPitch));
    (u64::from(rows) * u64::from(f.Depth)).saturating_sub(1) * u64::from(f.RowPitch) + last
}

/// The bytes one query of `kind` resolves to.
fn query_bytes(kind: u32) -> u64 {
    match kind {
        3 => 88,
        4..=7 => 16,
        _ => 8,
    }
}

/// The host's query type for a console one: the types the two share (occlusion, binary occlusion,
/// timestamp, pipeline statistics and the four stream-output streams). The console's predication
/// status has no host query.
fn host_query(method: &'static str, kind: u32) -> Option<D3D12_QUERY_TYPE> {
    if kind <= 7 {
        return Some(D3D12_QUERY_TYPE(kind as i32));
    }
    failures::failed(E_NOTIMPL, method, || format!("query type {kind}"));
    None
}

unsafe extern "system" fn copy_texture_region<T: List>(
    p: *mut Com<T>,
    dst: *const Location,
    x: u32,
    y: u32,
    z: u32,
    src: *const Location,
    area: *const D3D12_BOX,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    // SAFETY: the title's locations, or null.
    let named = |l: *const Location| unsafe { l.as_ref() }.and_then(|l| resource(l.resource));
    if let (Some(d), Some(s)) = (named(dst), named(src))
        && stored_apart("ID3D12GraphicsCommandList::CopyTextureRegion", d, s)
    {
        return;
    }
    // SAFETY: the title's location, or null.
    if let Some(l) = unsafe { dst.as_ref() }
        && l.kind == D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX.0 as u32
        && let Some(r) = resource(l.resource)
    {
        r.device.inner.fills.map_for_copy(&r.device.inner.gpu.device, r, Some(&[l.footprint.Offset as u32]));
    }
    // SAFETY: the title's location, or null.
    if let Some(l) = unsafe { src.as_ref() }
        && let Some(r) = resource(l.resource)
    {
        r.device.inner.fills.touch(r);
    }
    let (Some(d), Some(s)) = (location(dst), location(src)) else { return };
    // SAFETY: live host resources; the title's box, or null.
    rec(p).record_as(super::call_times::Kind::Copy, |l| unsafe { l.CopyTextureRegion(&d, x, y, z, &s, (!area.is_null()).then_some(area)) });
    rec(p).probe("CopyTextureRegion");
}

/// Whether a copy between `d` and `s` is one the host can't make, logged at `site`: a texture stored in another
/// format than the title's ([`super::resource::stored_form`]) copied to or from anything not stored the same way,
/// whose bytes are laid out in the title's format.
fn stored_apart(site: &'static str, d: &Resource, s: &Resource) -> bool {
    let (to, from) = (super::resource::stored_form(&d.desc), super::resource::stored_form(&s.desc));
    if to == from {
        return false;
    }
    failures::failed_each(E_NOTIMPL, site, "a texture stored in another format on the host", || {
        format!("to {:#x} (format {}), from {:#x} (format {})", d.address, d.desc.Format.0, s.address, s.desc.Format.0)
    });
    true
}

/// `CopyTextureRegionX`: the console's copy flags only tune its own copy engines.
unsafe extern "system" fn copy_texture_region_x(
    p: *mut Com<GraphicsList>,
    dst: *const Location,
    x: u32,
    y: u32,
    z: u32,
    src: *const Location,
    area: *const D3D12_BOX,
    _flags: u32,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    // SAFETY: the same shape without the flags.
    unsafe { copy_texture_region(p, dst, x, y, z, src, area) }
}

/// A buffer that starts inside its host buffer copies as a region of its own width.
unsafe extern "system" fn copy_resource<T: List>(p: *mut Com<T>, dst: *mut c_void, src: *mut c_void) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    let (Some(dr), Some(sr)) = (resource(dst), resource(src)) else { return };
    if stored_apart("ID3D12GraphicsCommandList::CopyResource", dr, sr) {
        return;
    }
    dr.device.inner.fills.map_for_copy(&dr.device.inner.gpu.device, dr, None);
    sr.device.inner.fills.touch(sr);
    let (d_at, s_at) = (dr.offset, sr.offset);
    if d_at == 0 && s_at == 0 && dr.whole() && sr.whole() && dr.shared().is_none() && sr.shared().is_none() {
        let (d, s) = (dr.host(), sr.host());
        // SAFETY: live host resources.
        rec(p).record_as(super::call_times::Kind::Copy, |l| unsafe { l.CopyResource(d, s) });
        rec(p).probe("CopyResource");
        return;
    }
    let copies = buffer_copies(dr, 0, sr, 0, dr.desc.Width);
    rec(p).record_as(super::call_times::Kind::Copy, |l| {
        for (d, d_at, s, s_at, n) in &copies {
            // SAFETY: live host buffers.
            unsafe { l.CopyBufferRegion(d, *d_at, s, *s_at, *n) };
        }
    });
    rec(p).probe("CopyResource");
}

unsafe extern "system" fn copy_resource_x(p: *mut Com<GraphicsList>, dst: *mut c_void, src: *mut c_void, _flags: u32) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    // SAFETY: the same shape without the flags.
    unsafe { copy_resource(p, dst, src) }
}

/// `SyncTopOfPipeX`/`SyncBottomOfPipeX(list, sync, control, address, size)`: the console's
/// explicit pipeline sync points, where later work waits for earlier work and its caches are
/// written back or invalidated over a range. The host has no ranged form. With enhanced barriers,
/// each is a global barrier from all work to all work, `COMMON` access on both sides: every write
/// before it made visible to any access after it (access bits named one by one would depend on the
/// device's features, resolve ones on sampler feedback). Without them, it is the widest legacy
/// pair: every UAV access, and an aliasing barrier over every placed resource.
unsafe extern "system" fn sync_x(p: *mut Com<GraphicsList>, _sync: u32, _control: u32, _address: u64, _size: usize) {
    rec(p).record_as(super::call_times::Kind::Barriers, |l| {
        if let Some(l7) = enhanced(l) {
            let global = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            };
            let group = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global },
            };
            // SAFETY: one global barrier, alive for the call.
            unsafe { l7.Barrier(&[group]) };
            return;
        }
        legacy_global(l);
    });
}

/// The widest legacy barrier pair: every UAV access, and an aliasing barrier over every placed
/// resource.
pub(super) fn legacy_global(l: &ID3D12GraphicsCommandList) {
    let uav = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: ManuallyDrop::new(None) }) },
    };
    let aliasing = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: ManuallyDrop::new(None),
                pResourceAfter: ManuallyDrop::new(None),
            }),
        },
    };
    // SAFETY: barriers naming no resource.
    unsafe { l.ResourceBarrier(&[uav, aliasing]) };
}

/// The list's enhanced-barrier interface, when the host's device supports enhanced barriers
/// (asked once per process).
pub(super) fn enhanced(l: &ID3D12GraphicsCommandList) -> Option<ID3D12GraphicsCommandList7> {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    let supported = *SUPPORTED.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a valid list and out pointer.
        if unsafe { l.GetDevice(&mut device) }.is_err() {
            return false;
        }
        // SAFETY: a valid device and the feature's own structure.
        device.is_some_and(|d| {
            unsafe { d.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut o).cast(), size_of_val(&o) as u32) }.is_ok()
        }) && o.EnhancedBarriersSupported.as_bool()
    });
    if supported { l.cast().ok() } else { None }
}

fn query_heap<'a>(raw: *mut c_void) -> Option<&'a ID3D12QueryHeap> {
    // SAFETY: the title's query heap pointer.
    unsafe { downcast::<QueryHeap>(raw) }.map(|q| &q.inner.host)
}

unsafe extern "system" fn begin_query<T: List>(p: *mut Com<T>, heap: *mut c_void, kind: u32, index: u32) {
    let (Some(h), Some(kind)) = (query_heap(heap), host_query("ID3D12GraphicsCommandList::BeginQuery", kind)) else { return };
    // SAFETY: a live host query heap.
    rec(p).record(|l| unsafe { l.BeginQuery(h, kind, index) });
}

unsafe extern "system" fn end_query<T: List>(p: *mut Com<T>, heap: *mut c_void, kind: u32, index: u32) {
    let (Some(h), Some(kind)) = (query_heap(heap), host_query("ID3D12GraphicsCommandList::EndQuery", kind)) else { return };
    // SAFETY: a live host query heap.
    rec(p).record(|l| unsafe { l.EndQuery(h, kind, index) });
}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: the results as 64-bit values into
/// the title's buffer.
unsafe extern "system" fn resolve_query_data<T: List>(
    p: *mut Com<T>,
    heap: *mut c_void,
    kind: u32,
    first: u32,
    count: u32,
    dst: *mut c_void,
    dst_offset: u64,
) {
    let (Some(h), Some(res)) = (query_heap(heap), resource(dst)) else { return };
    let Some(host) = host_query("ID3D12GraphicsCommandList::ResolveQueryData", kind) else { return };
    let need = u64::from(count) * query_bytes(kind);
    let pieces = res.pieces(dst_offset, need.max(1));
    if pieces.len() > 1 {
        failures::failed(E_NOTIMPL, "ID3D12GraphicsCommandList::ResolveQueryData (results across runs of title memory)", || {
            format!("buffer at {:#x}, offset {dst_offset:#x}, {need:#x} bytes", res.address)
        });
        return;
    }
    let Some((d, d_at, _)) = pieces.into_iter().next() else { return };
    // SAFETY: a live host query heap and buffer.
    rec(p).record(|l| unsafe { l.ResolveQueryData(h, host, first, count, &d, d_at) });
    rec(p).probe("ResolveQueryData");
}

/// `SetPredication(buffer, offset, op)`: draws and dispatches skip while the 64-bit value there is
/// zero (or not zero); a null buffer turns predication off.
unsafe extern "system" fn set_predication(p: *mut Com<GraphicsList>, buffer: *mut c_void, offset: u64, op: i32) {
    if buffer.is_null() {
        rec(p).set_predication(None);
        return;
    }
    let Some(res) = resource(buffer) else { return };
    let Some((b, at, _)) = res.pieces(offset, 8).into_iter().next() else { return };
    rec(p).set_predication(Some((b, at, D3D12_PREDICATION_OP(op))));
}

/// `SetPerfectOcclusionQueriesX(enable)`: the host's occlusion counts are always exact.
unsafe extern "system" fn set_perfect_occlusion_queries_x(_: *mut Com<GraphicsList>, _: i32) {}

/// Host buffer pieces in order: each buffer, where the bytes start in it, and how many it holds.
type Pieces = Vec<(ID3D12Resource, u64, u64)>;

/// The host buffers under `len` bytes at title GPU address `address`, for the GPU to read or with
/// `write` to write: the pieces of the title's buffer there (one per run of a buffer mapped out of
/// order), else the title memory there seen as a heap, which the list's allocator keeps open.
pub(super) fn host_spans(rec: &Recorder, address: u64, len: u64, write: bool) -> Result<(Pieces, Option<Arc<Chunk>>), String> {
    let _scope = owner_scope(Owner::GpuObjects);
    if let Some(r) = buffer_at(address) {
        let res = &r.inner;
        let at = address - res.address;
        if at + len > res.desc.Width {
            return Err(format!("{len:#x} bytes at {address:#x} run past the buffer there"));
        }
        let pieces: Pieces = res.pieces(at, len);
        for (host, ..) in &pieces {
            let mut heap = D3D12_HEAP_PROPERTIES::default();
            // SAFETY: a live host resource and an out struct.
            if write && unsafe { host.GetHeapProperties(Some(&mut heap), None) }.is_ok() && heap.Type == D3D12_HEAP_TYPE_UPLOAD {
                return Err(format!("{address:#x} is in an upload-heap buffer, which the host's GPU can't write"));
            }
        }
        return Ok((pieces, None));
    }
    if write && !xsemu_memory::gpu_visible::all(address..address + len) {
        super::activity::add(super::activity::Count::WritesRefused, 1);
        return Err(format!("{len:#x} bytes at {address:#x} aren't all title memory the title gave the GPU access to"));
    }
    let d = &rec.device().inner;
    let (chunk, at) = d.chunks.open(&d.gpu.device, &d.bindless, address, len).map_err(|e| e.message())?;
    let raw = chunk.raw().cloned().ok_or_else(|| format!("the host has no buffer over the title memory at {address:#x}"))?;
    Ok((vec![(raw, at, len)], Some(chunk)))
}

/// Writes `value` (one or two dwords) to title GPU address `address` once the work before it gets
/// to `mode`'s point.
fn write_value<T: List>(p: *mut Com<T>, site: &'static str, address: u64, value: u64, wide: bool, mode: D3D12_WRITEBUFFERIMMEDIATE_MODE) {
    let len = if wide { 8 } else { 4 };
    let rec = rec(p);
    let words = [address & !7, (address + len - 1) & !7];
    if let Some(fence) = words.iter().find_map(|&w| super::fence::at_word(w)) {
        if !wide || address & 7 != 0 {
            failures::failed(E_NOTIMPL, site, || format!("a {}-bit write at {address:#x}, part of a fence's 64-bit word", 8 * len));
            return;
        }
        if let Err(e) = rec.signal(fence.clone(), value) {
            failures::failed(e.code().0, site, || format!("a signal of the fence at {address:#x}: {e}"));
        }
        super::fence::watch(&fence, value);
        return;
    }
    let (pieces, chunk) = match host_spans(rec, address, len, true) {
        Ok(spans) => spans,
        Err(why) => {
            failures::failed(E_NOTIMPL, site, || why);
            return;
        }
    };
    // The host address of byte `k` of the span: a 64-bit word may straddle two runs.
    let host_at = |k: u64| {
        let mut start = 0;
        for (host, at, n) in &pieces {
            if k < start + n {
                // SAFETY: a live host buffer.
                return unsafe { host.GetGPUVirtualAddress() } + at + (k - start);
            }
            start += n;
        }
        unreachable!("the pieces cover the span")
    };
    let words = [(host_at(0), value as u32), (if wide { host_at(4) } else { 0 }, (value >> 32) as u32)];
    let params = words.map(|(d, v)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: d, Value: v });
    let modes = [mode; 2];
    let n = if wide { 2 } else { 1 };
    rec.record_holding(chunk, |l| {
        let Ok(l2) = l.cast::<ID3D12GraphicsCommandList2>() else { return };
        // SAFETY: parameters and modes of `n` entries, alive for the call.
        unsafe { l2.WriteBufferImmediate(n, params.as_ptr(), Some(modes.as_ptr())) };
    });
    rec.probe(site);
}

/// `WriteBufferImmediate(count, params, modes)`: the PC's, each `{ Dest, Value }` a 32-bit write to title GPU address
/// `Dest` at its mode's point (none given: the default, as on the PC), the same writes the console's labels make.
unsafe extern "system" fn write_buffer_immediate(
    p: *mut Com<GraphicsList>,
    count: u32,
    params: *const D3D12_WRITEBUFFERIMMEDIATE_PARAMETER,
    modes: *const D3D12_WRITEBUFFERIMMEDIATE_MODE,
) {
    const SITE: &str = "ID3D12GraphicsCommandList::WriteBufferImmediate";
    if count == 0 {
        return;
    }
    if params.is_null() {
        failures::failed(E_INVALIDARG, SITE, || format!("{count} writes and no parameters"));
        return;
    }
    // SAFETY: the title's `count` parameters, and `count` modes or null.
    let (params, modes) = unsafe {
        (std::slice::from_raw_parts(params, count as usize), (!modes.is_null()).then(|| std::slice::from_raw_parts(modes, count as usize)))
    };
    for (i, w) in params.iter().enumerate() {
        let mode = modes.map_or(D3D12_WRITEBUFFERIMMEDIATE_MODE_DEFAULT, |m| m[i]);
        if !(0..=2).contains(&mode.0) {
            failures::failed(E_INVALIDARG, SITE, || format!("write {i} to {:#x}: mode {}", w.Dest, mode.0));
            continue;
        }
        write_value(p, SITE, w.Dest, u64::from(w.Value), false, mode);
    }
}

/// `Write32BitValueBottomOfPipeX(address, value, flush, flags)`: after all the work before it.
unsafe extern "system" fn write32_bottom<T: List>(p: *mut Com<T>, address: u64, value: u32, _flush: u32, flags: u32) {
    const SITE: &str = "ID3D12GraphicsCommandList::Write32BitValueBottomOfPipeX";
    if flags != 0 {
        failures::failed(E_NOTIMPL, SITE, || format!("write flags {flags:#x}"));
        return;
    }
    write_value(p, SITE, address, u64::from(value), false, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT);
}

/// The flags of `Write64BitValueBottomOfPipeX` that write the GPU's timestamp instead of the
/// value: the references give 1 (and 2 for the system clock's), or 0x4 (and 0x8).
const GPU_STAMP_FLAGS: u32 = 0x1 | 0x4;

/// `Write64BitValueBottomOfPipeX(address, value, flush, flags)`: with a GPU timestamp flag, the
/// GPU's timestamp once the work before it is done, in the ticks `GetTimestampFrequency` reports.
/// The system clock's timestamp is the CPU's clock at that point, which the host's GPU can't write.
unsafe extern "system" fn write64_bottom<T: List>(p: *mut Com<T>, address: u64, value: u64, _flush: u32, flags: u32) {
    const SITE: &str = "ID3D12GraphicsCommandList::Write64BitValueBottomOfPipeX";
    if flags & !GPU_STAMP_FLAGS != 0 || flags.count_ones() > 1 {
        failures::failed(E_NOTIMPL, SITE, || format!("write flags {flags:#x}"));
        return;
    }
    if flags != 0 {
        static SEEN: AtomicU32 = AtomicU32::new(0);
        if SEEN.fetch_or(flags, Ordering::Relaxed) & flags == 0 {
            let _scope = owner_scope(Owner::GpuObjects);
            eprintln!("xsemu-core: d3d12_xs: {SITE}: timestamp flags {flags:#x}, the GPU's timestamp");
        }
        write_stamp(p, SITE, address);
        return;
    }
    write_value(p, SITE, address, value, true, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT);
}

/// Writes the GPU's timestamp to the 8 bytes at title GPU address `address` once the work before it
/// is done: a timestamp query of the list's allocator, resolved there.
fn write_stamp<T: List>(p: *mut Com<T>, site: &'static str, address: u64) {
    let rec = rec(p);
    if address & 7 != 0 || super::fence::at_word(address).is_some() {
        failures::failed(E_NOTIMPL, site, || format!("a timestamp at {address:#x}, unaligned or a fence's word"));
        return;
    }
    let (pieces, chunk) = match host_spans(rec, address, 8, true) {
        Ok(spans) => spans,
        Err(why) => {
            failures::failed(E_NOTIMPL, site, || why);
            return;
        }
    };
    let [(host, at, _)] = &pieces[..] else {
        failures::failed(E_NOTIMPL, site, || format!("a timestamp at {address:#x} across runs of title memory"));
        return;
    };
    if at & 7 != 0 {
        failures::failed(E_NOTIMPL, site, || format!("a timestamp at {address:#x}, {at:#x} into its host buffer"));
        return;
    }
    let (heap, index) = match rec.stamp() {
        Some(Ok(s)) => s,
        Some(Err(e)) => {
            failures::failed(e.code().0, site, || format!("a timestamp at {address:#x}: {e}"));
            return;
        }
        None => return,
    };
    rec.record_holding(chunk, |l| {
        // SAFETY: a query heap the allocator holds until it's reset, and a live host buffer.
        unsafe {
            l.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, index);
            l.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, index, 1, host, *at);
        }
    });
}

/// `Write32BitValueBottomOfPipe2X(address, value, sync, control, flags)`: the sync flags name
/// caches to flush first, which the host's write after all prior work leaves coherent.
unsafe extern "system" fn write32_bottom2(p: *mut Com<GraphicsList>, address: u64, value: u32, _sync: u32, _control: u32, flags: u32) {
    // SAFETY: the shape of the first form.
    unsafe { write32_bottom(p, address, value, 0, flags) }
}

unsafe extern "system" fn write64_bottom2(p: *mut Com<GraphicsList>, address: u64, value: u64, _sync: u32, _control: u32, flags: u32) {
    // SAFETY: the shape of the first form.
    unsafe { write64_bottom(p, address, value, 0, flags) }
}

/// `Write32BitValueTopOfPipeX(address, value)`: once the work before it has started.
unsafe extern "system" fn write32_top(p: *mut Com<GraphicsList>, address: u64, value: u32, _flags: u32) {
    const SITE: &str = "ID3D12GraphicsCommandList::Write32BitValueTopOfPipeX";
    write_value(p, SITE, address, u64::from(value), false, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN);
}

unsafe extern "system" fn write64_top(p: *mut Com<GraphicsList>, address: u64, value: u64, _flags: u32) {
    const SITE: &str = "ID3D12GraphicsCommandList::Write64BitValueTopOfPipeX";
    write_value(p, SITE, address, value, true, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN);
}

/// `Write32BitValueBottomOfShaderX(address, value, stage)`: once the shaders before it are done,
/// which the host only promises at the bottom of the pipe.
unsafe extern "system" fn write32_shader(p: *mut Com<GraphicsList>, address: u64, value: u32, _stage: u32) {
    const SITE: &str = "ID3D12GraphicsCommandList::Write32BitValueBottomOfShaderX";
    write_value(p, SITE, address, u64::from(value), false, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT);
}

/// `RSSetShadingRate(rate, combiners)`: the host's, where it shades at variable rates; elsewhere
/// every pixel is shaded, which costs only time. The combiners may be null (both passthrough).
unsafe extern "system" fn rs_set_shading_rate(p: *mut Com<GraphicsList>, rate: u32, combiners: *const u32) {
    const RATES: [u32; 7] = [0x0, 0x1, 0x4, 0x5, 0x6, 0x9, 0xa];
    let c = if combiners.is_null() {
        [0, 0]
    } else {
        // SAFETY: the title's two combiners.
        unsafe { [combiners.read_unaligned(), combiners.add(1).read_unaligned()] }
    };
    if !RATES.contains(&rate) || c.iter().any(|&c| c > 4) {
        failures::failed(E_INVALIDARG, "ID3D12GraphicsCommandList::RSSetShadingRate", || format!("rate {rate:#x}, combiners {c:?}"));
        return;
    }
    rec(p).set_shading_rate((D3D12_SHADING_RATE(rate as i32), c.map(|c| D3D12_SHADING_RATE_COMBINER(c as i32))));
}

/// `RSSetShadingRateImage(image)`: the console's per-tile shading rates, an `R8_UINT` 2D texture of D3D12's rates,
/// one texel per 8 by 8 pixels. Set on the host where it reads such an image with that tile (tier 2); elsewhere every
/// pixel is shaded at the base rate, which costs only time, and logged once. A null image clears it; anything but an
/// `R8_UINT` 2D texture fails by name.
unsafe extern "system" fn rs_set_shading_rate_image(p: *mut Com<GraphicsList>, image: *mut c_void) {
    const SITE: &str = "ID3D12GraphicsCommandList::RSSetShadingRateImage";
    let host = if image.is_null() {
        None
    } else {
        let Some(r) = resource(image) else {
            failures::failed(E_INVALIDARG, SITE, || format!("{image:?} isn't one of the Core's resources"));
            return;
        };
        if r.desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || r.desc.Format != windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UINT
        {
            failures::failed(E_INVALIDARG, SITE, || {
                format!("the texture at {:#x}: {:?}, {:?}", r.address, r.desc.Dimension, r.desc.Format)
            });
            return;
        }
        Some(r.host().clone())
    };
    let wanted = host.is_some();
    if !rec(p).set_shading_rate_image(host) && wanted {
        failures::failed(E_NOTIMPL, SITE, || {
            format!("the host has no tier 2 shading rate image with {0}x{0} tiles: every pixel is shaded", super::list::SHADING_RATE_TILE)
        });
    }
}

/// `RSSetShadingRateX(settings)`: the console's own shading-rate controls. Every pixel is shaded,
/// which costs only time.
unsafe extern "system" fn rs_set_shading_rate_x(_: *mut Com<GraphicsList>, _settings: *const c_void) {}

/// `AllocateFromCommandAllocatorX(size, alignment)`: `size` bytes at a multiple of `alignment` (a power of two; 0
/// takes 1) from the list's allocator, which the title writes with the CPU and hands the GPU at the same address, as a
/// root view or a table, until it resets the allocator. Null when it can't be had.
unsafe extern "system" fn allocate_from_command_allocator_x(p: *mut Com<GraphicsList>, size: u32, alignment: u32) -> *mut c_void {
    let align = u64::from(alignment.max(1));
    let got = if align.is_power_of_two() {
        rec(p).allocate(u64::from(size), align).unwrap_or_else(|| Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL)))
    } else {
        Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))
    };
    match got {
        Ok(at) => at as *mut c_void,
        Err(e) => {
            failures::failed(e.code().0, "ID3D12GraphicsCommandList::AllocateFromCommandAllocatorX", || {
                format!("p = {p:?}, size = {size:#x}, alignment = {alignment:#x}: {e}")
            });
            std::ptr::null_mut()
        }
    }
}

/// `SetShaderScratchSpaceX(flags, address, bytes, waves)`: memory for the console's shaders to
/// spill into; the host's driver gives its own shaders theirs.
unsafe extern "system" fn set_shader_scratch_space_x(_: *mut Com<GraphicsList>, _flags: u32, _address: u64, _bytes: u64, _waves: u32) {}

fn wait_value<T: List>(p: *mut Com<T>, site: &'static str, wait: Wait) {
    let len = if wait.wide { 8 } else { 4 };
    let wait = Wait { gpu_only: !super::fill::readable(wait.address, len), ..wait };
    if let Err(e) = rec(p).wait(wait) {
        failures::failed(e.code().0, site, || format!("{wait:?}: {e}"));
    }
}

/// `Wait32BitValueX(address, func, reference, mask, flags)`.
unsafe extern "system" fn wait32<T: List>(p: *mut Com<T>, address: u64, func: u32, reference: u32, mask: u32, _flags: u32) {
    let w = Wait::new(address, false, func, u64::from(reference), u64::from(mask));
    wait_value(p, "ID3D12GraphicsCommandList::Wait32BitValueX", w);
}

/// `Wait64BitValueX(address, func, reference, flags)`.
unsafe extern "system" fn wait64<T: List>(p: *mut Com<T>, address: u64, func: u32, reference: u64, _flags: u32) {
    wait_value(p, "ID3D12GraphicsCommandList::Wait64BitValueX", Wait::new(address, true, func, reference, 0));
}

/// `CopyMemoryToMemoryX(dst, src, bytes, flags)`: a buffer copy between title GPU addresses.
unsafe extern "system" fn copy_memory<T: List>(p: *mut Com<T>, dst: u64, src: u64, bytes: u64, _flags: u32) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    const SITE: &str = "ID3D12GraphicsCommandList::CopyMemoryToMemoryX";
    if bytes == 0 {
        return;
    }
    let rec = rec(p);
    let spans = host_spans(rec, dst, bytes, true).and_then(|d| Ok((d, host_spans(rec, src, bytes, false)?)));
    let ((d, d_chunk), (s, s_chunk)) = match spans {
        Ok(spans) => spans,
        Err(why) => {
            failures::failed(E_NOTIMPL, SITE, || format!("{bytes:#x} bytes from {src:#x} to {dst:#x}: {why}"));
            return;
        }
    };
    rec.record_holding_as(super::call_times::Kind::Copy, d_chunk.into_iter().chain(s_chunk), |l| {
        // One copy per stretch that lies in one piece on both sides.
        let (mut di, mut si, mut d_used, mut s_used) = (0, 0, 0, 0);
        while di < d.len() && si < s.len() {
            let ((dh, d_at, dn), (sh, s_at, sn)) = (&d[di], &s[si]);
            let n = (dn - d_used).min(sn - s_used);
            // SAFETY: live host buffers.
            unsafe { l.CopyBufferRegion(dh, d_at + d_used, sh, s_at + s_used, n) };
            d_used += n;
            s_used += n;
            if d_used == *dn {
                (di, d_used) = (di + 1, 0);
            }
            if s_used == *sn {
                (si, s_used) = (si + 1, 0);
            }
        }
    });
}

/// The bytes of fill pattern staged at once: the copies that repeat it each cover this much.
const PATTERN: u64 = 16 << 10;

/// Fills `bytes` at title GPU address `dst` with `value` repeated, by copies from a pattern staged
/// in the list's upload memory.
fn fill<T: List>(p: *mut Com<T>, site: &'static str, dst: u64, bytes: u64, value: &[u32]) {
    let unit = 4 * value.len() as u64;
    if bytes == 0 {
        return;
    }
    if !bytes.is_multiple_of(unit) || !dst.is_multiple_of(4) {
        failures::failed(E_INVALIDARG, site, || format!("{bytes:#x} bytes at {dst:#x} in {unit}-byte values"));
        return;
    }
    let rec = rec(p);
    let (pieces, chunk) = match host_spans(rec, dst, bytes, true) {
        Ok(spans) => spans,
        Err(why) => {
            failures::failed(E_NOTIMPL, site, || format!("{bytes:#x} bytes at {dst:#x}: {why}"));
            return;
        }
    };
    let pattern: Vec<u32> = {
        let _scope = owner_scope(Owner::GpuObjects);
        value.iter().copied().cycle().take(((bytes.min(PATTERN) + unit) / 4) as usize).collect()
    };
    let (s, s_at) = match rec.staged(&pattern) {
        Some(Ok(staged)) => staged,
        Some(Err(e)) => {
            failures::failed(e.code().0, site, || format!("no upload memory for the pattern: {e}"));
            return;
        }
        None => return,
    };
    rec.record_holding_as(super::call_times::Kind::Clear, chunk, |l| {
        // Each piece reads the pattern from its own phase in it: a piece may start mid-value. The
        // pattern is one value longer than any copy, for that.
        let mut start = 0;
        for (d, d_at, len) in &pieces {
            let phase = start % unit;
            let mut done = 0;
            while done < *len {
                let n = (len - done).min(PATTERN);
                // SAFETY: live host buffers.
                unsafe { l.CopyBufferRegion(d, d_at + done, &s, s_at + phase, n) };
                done += n;
            }
            start += len;
        }
    });
}

/// `FillMemoryWith32BitValueX(dst, bytes, value, flags)`.
unsafe extern "system" fn fill32<T: List>(p: *mut Com<T>, dst: u64, bytes: u64, value: u32, _flags: u32) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    fill(p, "ID3D12GraphicsCommandList::FillMemoryWith32BitValueX", dst, bytes, &[value]);
}

/// `FillMemoryWith64BitValueX(dst, bytes, value, flags)`.
unsafe extern "system" fn fill64(p: *mut Com<GraphicsList>, dst: u64, bytes: u64, value: u64, _flags: u32) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    fill(p, "ID3D12GraphicsCommandList::FillMemoryWith64BitValueX", dst, bytes, &[value as u32, (value >> 32) as u32]);
}

/// `FillMemoryWith128BitValueX(dst, bytes, value[4], flags)`.
unsafe extern "system" fn fill128(p: *mut Com<GraphicsList>, dst: u64, bytes: u64, value: *const [u32; 4], _flags: u32) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    // SAFETY: the title's four values, or null.
    let Some(v) = (unsafe { value.as_ref() }) else { return };
    fill(p, "ID3D12GraphicsCommandList::FillMemoryWith128BitValueX", dst, bytes, v);
}

/// `ResolveSubresource(dst, dst subresource, src, src subresource, format)`.
unsafe extern "system" fn resolve_subresource(
    p: *mut Com<GraphicsList>,
    dst: *mut c_void,
    dst_sub: u32,
    src: *mut c_void,
    src_sub: u32,
    format: u32,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    let (Some(d), Some(s)) = (resource(dst), resource(src)) else { return };
    if stored_apart("ID3D12GraphicsCommandList::ResolveSubresource", d, s) {
        return;
    }
    let stored = super::resource::rendered_as(&d.desc).and_then(|_| crate::formats::dxgi::rendered_as(format));
    let format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(stored.unwrap_or(format) as i32);
    // SAFETY: live host textures.
    rec(p).record(|l| unsafe { l.ResolveSubresource(d.host(), dst_sub, s.host(), src_sub, format) });
}

/// `ResolveSubresourceRegion(dst, dst subresource, x, y, src, src subresource, area, format, mode)`: the PC's call on
/// `ID3D12GraphicsCommandList1`, with the same modes. A null area resolves the whole subresource. The sampler-feedback
/// modes need feedback maps, which the Core doesn't make, so they are failed and logged.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "system" fn resolve_subresource_region(
    p: *mut Com<GraphicsList>,
    dst: *mut c_void,
    dst_sub: u32,
    x: u32,
    y: u32,
    src: *mut c_void,
    src_sub: u32,
    area: *mut RECT,
    format: u32,
    mode: D3D12_RESOLVE_MODE,
) {
    const SITE: &str = "ID3D12GraphicsCommandList::ResolveSubresourceRegion";
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Copy);
    let (Some(d), Some(s)) = (resource(dst), resource(src)) else { return };
    if !(D3D12_RESOLVE_MODE_DECOMPRESS.0..=D3D12_RESOLVE_MODE_AVERAGE.0).contains(&mode.0) {
        failures::failed(E_NOTIMPL, SITE, || format!("resolve mode {}", mode.0));
        return;
    }
    if stored_apart(SITE, d, s) {
        return;
    }
    let stored = super::resource::rendered_as(&d.desc).and_then(|_| crate::formats::dxgi::rendered_as(format));
    let format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(stored.unwrap_or(format) as i32);
    // SAFETY: the title's area, or null, read now: the host list copies it when it records.
    let area = unsafe { area.as_ref() }.copied();
    rec(p).record(|l| match l.cast::<ID3D12GraphicsCommandList1>() {
        // SAFETY: live host textures, and the area copied above.
        Ok(l1) => unsafe {
            let area = area.as_ref().map_or(std::ptr::null_mut(), |r| std::ptr::from_ref(r).cast_mut());
            l1.ResolveSubresourceRegion(d.host(), dst_sub, x, y, s.host(), src_sub, Some(area), format, mode);
        },
        Err(e) => {
            failures::failed(e.code().0, SITE, || "the host list has no ID3D12GraphicsCommandList1".into());
        }
    });
}

/// `DiscardResource(resource, region)`: the region's layout is the PC's. A buffer that is part of its chunk's buffer
/// keeps its bytes, which a discard allows: the chunk's other bytes aren't the title's to discard.
unsafe extern "system" fn discard_resource(p: *mut Com<GraphicsList>, res: *mut c_void, region: *const D3D12_DISCARD_REGION) {
    let Some(r) = resource(res).filter(|r| r.whole() && r.shared().is_none()) else { return };
    // SAFETY: a live host resource and the title's region, or null.
    rec(p).record(|l| unsafe { l.DiscardResource(r.host(), (!region.is_null()).then_some(region)) });
}

fn queries<T: List>() -> [(&'static str, usize); 3] {
    [
        ("BeginQuery", begin_query::<T> as *const () as usize),
        ("EndQuery", end_query::<T> as *const () as usize),
        ("ResolveQueryData", resolve_query_data::<T> as *const () as usize),
    ]
}

/// Commands whose work has no host form and nothing the title reads back depends on: the driver's
/// hints and the GPU's performance counters, which only profiling reads. Recorded as nothing,
/// answering 0 (S_OK where a result is asked for).
unsafe extern "system" fn ignored(_: *mut Com<GraphicsList>) -> u64 {
    0
}

pub fn graphics() -> Vec<(&'static str, usize)> {
    vec![
        ("ResourceBarrier", resource_barrier::<GraphicsList> as *const () as usize),
        ("ClearRenderTargetView", clear_rtv as *const () as usize),
        ("ClearDepthStencilView", clear_dsv as *const () as usize),
        ("ClearUnorderedAccessViewUint", clear_uav_uint as *const () as usize),
        ("ClearUnorderedAccessViewFloat", clear_uav_float as *const () as usize),
        ("CopyBufferRegion", copy_buffer_region::<GraphicsList> as *const () as usize),
        ("CopyTextureRegion", copy_texture_region::<GraphicsList> as *const () as usize),
        ("CopyTextureRegionX", copy_texture_region_x as *const () as usize),
        ("CopyResource", copy_resource::<GraphicsList> as *const () as usize),
        ("CopyResourceX", copy_resource_x as *const () as usize),
        ("SyncTopOfPipeX", sync_x as *const () as usize),
        ("SyncBottomOfPipeX", sync_x as *const () as usize),
        ("SetPredication", set_predication as *const () as usize),
        ("SetPerfectOcclusionQueriesX", set_perfect_occlusion_queries_x as *const () as usize),
        ("DriverHintX", ignored as *const () as usize),
        ("StartCountersX", ignored as *const () as usize),
        ("SampleCountersX", ignored as *const () as usize),
        ("StopCountersX", ignored as *const () as usize),
        // Scheduling, binning, prefetch and hierarchical-stencil hints: they change how fast the console's GPU does
        // the work, never what it writes, and the host driver makes its own choices.
        ("SetGraphicsShaderLimitsX", ignored as *const () as usize),
        ("SetComputeShaderLimitsX", ignored as *const () as usize),
        ("SetDeferredPrimitiveBatchBinningX", ignored as *const () as usize),
        ("DeferredPrimitiveBreakBatchX", ignored as *const () as usize),
        ("PrefetchMemoryX", ignored as *const () as usize),
        ("PrefetchPipelineStateX", ignored as *const () as usize),
        ("SetHiStencilControlX", ignored as *const () as usize),
        ("SetHiStencilStateX", ignored as *const () as usize),
        ("NopX", ignored as *const () as usize),
        ("Write32BitValueBottomOfPipeX", write32_bottom::<GraphicsList> as *const () as usize),
        ("WriteBufferImmediate", write_buffer_immediate as *const () as usize),
        ("Write64BitValueBottomOfPipeX", write64_bottom::<GraphicsList> as *const () as usize),
        ("Write32BitValueTopOfPipeX", write32_top as *const () as usize),
        ("Write64BitValueTopOfPipeX", write64_top as *const () as usize),
        ("Write32BitValueBottomOfShaderX", write32_shader as *const () as usize),
        ("Write32BitValueBottomOfPipe2X", write32_bottom2 as *const () as usize),
        ("Write64BitValueBottomOfPipe2X", write64_bottom2 as *const () as usize),
        ("Wait32BitValueX", wait32::<GraphicsList> as *const () as usize),
        ("Wait64BitValueX", wait64::<GraphicsList> as *const () as usize),
        ("CopyMemoryToMemoryX", copy_memory::<GraphicsList> as *const () as usize),
        ("CopyTiles", copy_tiles::<GraphicsList> as *const () as usize),
        ("FillMemoryWith32BitValueX", fill32::<GraphicsList> as *const () as usize),
        ("FillMemoryWith64BitValueX", fill64 as *const () as usize),
        ("FillMemoryWith128BitValueX", fill128 as *const () as usize),
        ("ResolveSubresource", resolve_subresource as *const () as usize),
        ("ResolveSubresourceRegion", resolve_subresource_region as *const () as usize),
        ("AtomicCopyBufferUINT", atomic_copy32 as *const () as usize),
        ("AtomicCopyBufferUINT64", atomic_copy64 as *const () as usize),
        ("DiscardResource", discard_resource as *const () as usize),
        ("RSSetShadingRate", rs_set_shading_rate as *const () as usize),
        ("RSSetShadingRateX", rs_set_shading_rate_x as *const () as usize),
        ("RSSetShadingRateImage", rs_set_shading_rate_image as *const () as usize),
        ("SetShaderScratchSpaceX", set_shader_scratch_space_x as *const () as usize),
        ("AllocateFromCommandAllocatorX", allocate_from_command_allocator_x as *const () as usize),
    ]
    .into_iter()
    .chain(queries::<GraphicsList>())
    .collect()
}

pub fn dma() -> Vec<(&'static str, usize)> {
    vec![
        ("ResourceBarrier", resource_barrier::<DmaList> as *const () as usize),
        ("CopyBufferRegion", copy_buffer_region::<DmaList> as *const () as usize),
        ("CopyTextureRegion", copy_texture_region::<DmaList> as *const () as usize),
        ("CopyResource", copy_resource::<DmaList> as *const () as usize),
        ("Write64BitValueBottomOfPipeX", write64_bottom::<DmaList> as *const () as usize),
        ("Wait64BitValueX", wait64::<DmaList> as *const () as usize),
        ("CopyMemoryToMemoryX", copy_memory::<DmaList> as *const () as usize),
        ("CopyTiles", copy_tiles::<DmaList> as *const () as usize),
        ("FillMemoryWith32BitValueX", fill32::<DmaList> as *const () as usize),
    ]
    .into_iter()
    .chain(queries::<DmaList>())
    .collect()
}
