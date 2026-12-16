//! Draws on the graphics list: the input-assembler, rasterizer and output-merger state, kept on the list ([`DrawState`])
//! so it carries over when the list is cut into host segments, and `DrawInstanced`, `DrawIndexedInstanced` and
//! `DispatchMesh`, which bind each stage's `b0` and the shared `b1` from the binder (`Recorder::draw`), and
//! `ExecuteIndirect`.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use std::ffi::c_void;
use std::sync::OnceLock;

use super::com::{Com, ComPtr, E_INVALIDARG, E_NOTIMPL, downcast};
use super::commands::queue_state;
use super::descriptors::{DSV, RTV, ViewRecord, host_view};
use super::device::DESCRIPTOR_SIZES;
use super::failures::failed;
use super::graphics::Expanded;
use super::list::{Gathered, GraphicsList, List, Recorder};
use super::pageables::{CommandSignature, Indirect};
use super::resource::Resource;
use xsemu_shader::binding::{VERTEX_BUFFER_SLOTS, vertex_buffer};
use xsemu_telemetry::Owner;
use xsemu_telemetry::alloc::owner_scope;

/// What a draw takes from the list besides its pipeline and root arguments, as the host gets it.
#[derive(Clone)]
pub struct DrawState {
    pub targets: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    pub depth: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
    pub viewports: Vec<D3D12_VIEWPORT>,
    pub scissors: Vec<RECT>,
    pub topology: D3D_PRIMITIVE_TOPOLOGY,
    pub blend_factor: [f32; 4],
    pub stencil_ref: u32,
    /// The title's programmable sample positions (`SetSamplePositions`): samples per pixel, pixels, and each
    /// position as D3D12 packs it (two signed 4-bit sixteenths); `None` for the standard positions.
    pub sample_positions: Option<(u32, u32, Vec<D3D12_SAMPLE_POSITION>)>,
    /// The back faces' stencil reference where the title set one apart from the front's (`OMSetFrontAndBackStencilRef`).
    pub stencil_back: Option<u32>,
    /// The depth-bounds test's range (`OMSetDepthBoundsX`), `None` while the title hasn't set one.
    pub depth_bounds: Option<[f32; 2]>,
    /// The views a view-instanced pipeline draws (`SetViewInstanceMask`). Only such pipelines read it, and the Core
    /// doesn't build them yet ([`super::graphics::Graphics::unbuilt`]), so it is kept for them and not set on the host.
    pub view_instance_mask: u32,
    /// The index buffer at its host address.
    pub index: Option<D3D12_INDEX_BUFFER_VIEW>,
    /// Each input-assembler slot's V#, for `b1`: translated vertex programs fetch their own vertices.
    pub vertex_buffers: [[u32; 4]; VERTEX_BUFFER_SLOTS as usize],
    /// Whether the segment being recorded has all of it.
    pub applied: bool,
    /// The expansion of the pipeline it was applied for, whose draws take the host topology it names.
    pub applied_expansion: Expanded,
    /// How many passes back from the present the nearest render or depth target that feeds it is ([`super::feeds`]): its
    /// draws wait for their pipeline.
    pub feeds: Option<u8>,
    /// Under `gpu.frame_diag`, the host resources of the render targets and depth target.
    pub diag_targets: Vec<usize>,
    pub diag_depth: Option<usize>,
}

/// D3D12's state for a list that set none: blend factor ones, everything else zero or none.
impl Default for DrawState {
    fn default() -> DrawState {
        DrawState {
            targets: Vec::new(),
            depth: None,
            viewports: Vec::new(),
            scissors: Vec::new(),
            topology: D3D_PRIMITIVE_TOPOLOGY(0),
            blend_factor: [1.0; 4],
            stencil_ref: 0,
            sample_positions: None,
            stencil_back: None,
            depth_bounds: None,
            view_instance_mask: 0,
            index: None,
            vertex_buffers: [[0; 4]; VERTEX_BUFFER_SLOTS as usize],
            applied: false,
            applied_expansion: Expanded::None,
            feeds: None,
            diag_targets: Vec::new(),
            diag_depth: None,
        }
    }
}

impl DrawState {
    /// Gives the host list all of it, for a pipeline whose draws expand `expanded`: the host draws a rectangle or quad
    /// list in the topology its geometry shader takes, whatever topology the title set.
    pub fn apply(&mut self, l: &ID3D12GraphicsCommandList, expanded: Expanded) {
        let topology = expanded.draw_topology().map_or(self.topology, D3D_PRIMITIVE_TOPOLOGY);
        let targets = (!self.targets.is_empty()).then_some(self.targets.as_ptr());
        // SAFETY: a recording host list; the views are the title's, live until the GPU is done with them.
        unsafe {
            l.OMSetRenderTargets(self.targets.len() as u32, targets, false, self.depth.as_ref().map(|d| d as *const _));
            l.RSSetViewports(&self.viewports);
            l.RSSetScissorRects(&self.scissors);
            l.IASetPrimitiveTopology(topology);
            l.OMSetBlendFactor(Some(&self.blend_factor));
            l.OMSetStencilRef(self.stencil_ref);
            l.IASetIndexBuffer(self.index.as_ref().map(|v| v as *const _));
        }
        if let Some((samples, pixels, positions)) = &self.sample_positions {
            match l.cast::<ID3D12GraphicsCommandList1>() {
                Ok(l) if sample_positions_programmable(&l) => {
                    // SAFETY: as above; `positions` holds `samples * pixels` entries.
                    unsafe { l.SetSamplePositions(*samples, *pixels, positions.as_ptr()) };
                }
                _ => {
                    let (samples, pixels) = (*samples, *pixels);
                    failed(E_NOTIMPL, "ID3D12GraphicsCommandList::SetSamplePositions", || {
                        format!(
                            "{samples} samples over {pixels} pixels: the host has no programmable sample positions, so its draws use the standard ones"
                        )
                    });
                }
            }
        }
        if let Some(back) = self.stencil_back.filter(|&b| b != self.stencil_ref) {
            match l.cast::<ID3D12GraphicsCommandList8>() {
                Ok(l) if two_sided_stencil_refs(&l) => {
                    // SAFETY: as above.
                    unsafe { l.OMSetFrontAndBackStencilRef(self.stencil_ref, back) };
                }
                _ => {
                    let front = self.stencil_ref;
                    failed(E_NOTIMPL, "ID3D12GraphicsCommandList::OMSetFrontAndBackStencilRef", || {
                        format!("front {front}, back {back}: the host has one stencil reference, so back faces test against the front's")
                    });
                }
            }
        }
        if let Some([min, max]) = self.depth_bounds {
            match l.cast::<ID3D12GraphicsCommandList1>() {
                Ok(l) if depth_bounds_tested(&l) => {
                    // SAFETY: as above.
                    unsafe { l.OMSetDepthBounds(min, max) };
                }
                _ if min <= 0.0 && max >= 1.0 => {}
                _ => {
                    failed(E_NOTIMPL, "ID3D12GraphicsCommandList::OMSetDepthBoundsX", || {
                        format!("[{min}, {max}]: the host has no depth-bounds test, so its draws test none")
                    });
                }
            }
        }
        self.applied = true;
        self.applied_expansion = expanded;
    }
}

/// Whether the host device takes programmable sample positions (`D3D12_OPTIONS2`, tier 1 or 2), asked once.
fn sample_positions_programmable(l: &ID3D12GraphicsCommandList1) -> bool {
    static TAKEN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TAKEN.get_or_init(|| {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a recording host list's device, and a feature query into a struct of its size.
        let asked = unsafe {
            l.GetDevice(&mut device).is_ok()
                && device.is_some_and(|d| {
                    let out = (&raw mut options).cast();
                    d.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS2, out, size_of_val(&options) as u32).is_ok()
                })
        };
        asked && options.ProgrammableSamplePositionsTier != D3D12_PROGRAMMABLE_SAMPLE_POSITIONS_TIER_NOT_SUPPORTED
    })
}

/// Whether the host device takes separate front and back stencil references (`D3D12_OPTIONS14`), asked once.
fn two_sided_stencil_refs(l: &ID3D12GraphicsCommandList8) -> bool {
    static TAKEN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TAKEN.get_or_init(|| {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS14::default();
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a recording host list's device, and a feature query into a struct of its size.
        let asked = unsafe {
            l.GetDevice(&mut device).is_ok()
                && device.is_some_and(|d| {
                    let out = (&raw mut options).cast();
                    d.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS14, out, size_of_val(&options) as u32).is_ok()
                })
        };
        asked && options.IndependentFrontAndBackStencilRefMaskSupported.as_bool()
    })
}

/// Whether the host device has the depth-bounds test (`D3D12_OPTIONS2`), asked once: the process has one host device.
fn depth_bounds_tested(l: &ID3D12GraphicsCommandList1) -> bool {
    static TESTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TESTED.get_or_init(|| {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a recording host list's device, and a feature query into a struct of its size.
        let asked = unsafe {
            l.GetDevice(&mut device).is_ok()
                && device.is_some_and(|d| {
                    let out = (&raw mut options).cast();
                    d.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS2, out, size_of_val(&options) as u32).is_ok()
                })
        };
        asked && options.DepthBoundsTestSupported.as_bool()
    })
}

fn rec<'a>(p: *mut Com<GraphicsList>) -> &'a Recorder {
    // SAFETY: the table only reaches these functions through our graphics lists.
    unsafe { (*p).inner.rec() }
}

/// The title's array of `count` items, empty for null.
fn items<'a, T>(count: u32, at: *const T) -> &'a [T] {
    if at.is_null() || count == 0 {
        &[]
    } else {
        // SAFETY: the title's array of `count` items.
        unsafe { std::slice::from_raw_parts(at, count as usize) }
    }
}

unsafe extern "system" fn set_topology(p: *mut Com<GraphicsList>, topology: u32) {
    let _scope = owner_scope(Owner::GpuObjects);
    rec(p).draw_state(|s| s.topology = D3D_PRIMITIVE_TOPOLOGY(topology as i32));
}

unsafe extern "system" fn set_viewports(p: *mut Com<GraphicsList>, count: u32, viewports: *const D3D12_VIEWPORT) {
    let _scope = owner_scope(Owner::GpuObjects);
    let v = items(count, viewports).to_vec();
    rec(p).draw_state(|s| s.viewports = v);
}

unsafe extern "system" fn set_scissors(p: *mut Com<GraphicsList>, count: u32, rects: *const RECT) {
    let _scope = owner_scope(Owner::GpuObjects);
    let r = items(count, rects).to_vec();
    rec(p).draw_state(|s| s.scissors = r);
}

unsafe extern "system" fn set_blend_factor(p: *mut Com<GraphicsList>, factor: *const [f32; 4]) {
    let _scope = owner_scope(Owner::GpuObjects);
    // SAFETY: the title's four floats, or null for ones.
    let f = unsafe { factor.as_ref() }.copied().unwrap_or([1.0; 4]);
    rec(p).draw_state(|s| s.blend_factor = f);
}

/// `SetViewInstanceMask(mask)`: kept with the list's state for view-instanced pipelines.
unsafe extern "system" fn set_view_instance_mask(p: *mut Com<GraphicsList>, mask: u32) {
    let _scope = owner_scope(Owner::GpuObjects);
    rec(p).draw_state(|s| s.view_instance_mask = mask);
}

unsafe extern "system" fn set_stencil_ref(p: *mut Com<GraphicsList>, stencil: u32) {
    let _scope = owner_scope(Owner::GpuObjects);
    rec(p).draw_state(|s| {
        s.stencil_ref = stencil;
        s.stencil_back = None;
    });
}

/// `OMSetFrontAndBackStencilRef(front, back)`: the PC's, on a host that takes two references; one that doesn't tests
/// back faces against the front's, and says so when they differ.
unsafe extern "system" fn set_front_and_back_stencil_ref(p: *mut Com<GraphicsList>, front: u32, back: u32) {
    let _scope = owner_scope(Owner::GpuObjects);
    rec(p).draw_state(|s| {
        s.stencil_ref = front;
        s.stencil_back = Some(back);
    });
}

/// `OMSetDepthBoundsX(min, max)` and the PC's `OMSetDepthBounds`, which titles may call too: the same test.
unsafe extern "system" fn set_depth_bounds(p: *mut Com<GraphicsList>, min: f32, max: f32) {
    let _scope = owner_scope(Owner::GpuObjects);
    rec(p).draw_state(|s| s.depth_bounds = Some([min, max]));
}

/// `SetSamplePositions(samples, pixels, positions)`: the PC's, kept with the list's state so every host list the
/// list is cut into gets it; zero samples or pixels, or no positions, go back to the standard positions.
unsafe extern "system" fn set_sample_positions(
    p: *mut Com<GraphicsList>,
    samples: u32,
    pixels: u32,
    positions: *const D3D12_SAMPLE_POSITION,
) {
    let _scope = owner_scope(Owner::GpuObjects);
    let n = samples as usize * pixels as usize;
    let kept = if n == 0 || positions.is_null() {
        None
    } else if n > 64 {
        failed(E_INVALIDARG, "ID3D12GraphicsCommandList::SetSamplePositions", || format!("{samples} samples over {pixels} pixels"));
        return;
    } else {
        // SAFETY: the title's `samples * pixels` positions.
        Some((samples, pixels, unsafe { std::slice::from_raw_parts(positions, n) }.to_vec()))
    };
    rec(p).draw_state(|s| s.sample_positions = kept);
}

/// `OMSetSampleMaskX(mask)`: the host takes the sample mask from the pipeline only, so a mask that leaves samples out
/// is logged and draws with the pipeline's.
unsafe extern "system" fn set_sample_mask(_: *mut Com<GraphicsList>, mask: u32) {
    if mask != u32::MAX {
        failed(E_NOTIMPL, "ID3D12GraphicsCommandList::OMSetSampleMaskX", || format!("mask {mask:#x}; the pipeline's draws instead"));
    }
}

/// `SetPixelShaderDepthForceZOrderX(force)`: when the GPU tests depth for a pixel program that writes it, a scheduling
/// choice the host makes itself.
unsafe extern "system" fn set_pixel_shader_depth_force_z_order(_: *mut Com<GraphicsList>, _force: u32) {}

/// A view descriptor's host view, failing by name for one that holds no live view.
fn view(site: &'static str, handle: u64, kind: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    // SAFETY: a view descriptor in title memory.
    let found = unsafe { host_view(handle, kind) }.map(|(_, h)| h);
    if found.is_none() {
        failed(E_INVALIDARG, site, || format!("the descriptor at {handle:#x} holds no live view; the list keeps no targets"));
    }
    found
}

pub(super) unsafe extern "system" fn set_render_targets(
    p: *mut Com<GraphicsList>,
    count: u32,
    targets: *const u64,
    one_range: i32,
    depth: *const u64,
) {
    const SITE: &str = "command list::OMSetRenderTargets";
    let _scope = owner_scope(Owner::GpuObjects);
    let device = &rec(p).device().inner;
    let handles: Vec<u64> = if one_range != 0 && count > 0 && !targets.is_null() {
        // SAFETY: the title's first handle of a range of `count` views.
        let first = unsafe { *targets };
        (0..u64::from(count)).map(|k| first + k * u64::from(DESCRIPTOR_SIZES[RTV as usize])).collect()
    } else {
        items(count, targets).to_vec()
    };
    let views: Option<Vec<_>> = handles
        .iter()
        // SAFETY: a render target view descriptor in title memory.
        .map(|&h| match unsafe { ViewRecord::read(h, RTV) } {
            Some(r) if r.is_null() => match device.views.null_rtv(&device.gpu.device, (r.has_desc != 0).then_some(r.desc)) {
                Ok(v) => Some(v),
                Err(e) => {
                    failed(e.code().0, SITE, || format!("no host descriptor for the null view at {h:#x}; the list keeps no targets"));
                    None
                }
            },
            _ => view(SITE, h, RTV),
        })
        .collect();
    let depth_handle = depth;
    // SAFETY: the title's depth handle, or null; a null depth view is no depth buffer.
    let depth = unsafe { depth.as_ref() }.copied().filter(|&h| !unsafe { ViewRecord::read(h, DSV) }.is_some_and(|r| r.is_null()));
    let depth = depth.map(|h| view(SITE, h, DSV));
    let (targets, depth) = match (views, depth) {
        (Some(v), None) => (v, None),
        (Some(v), Some(Some(d))) => (v, Some(d)),
        _ => (Vec::new(), None),
    };
    let feeds = if super::feeds::any() {
        let written = |h: u64, kind: u32| {
            // SAFETY: a view descriptor in title memory, read once above.
            unsafe { ViewRecord::read(h, kind) }
                .filter(|r| !r.is_null())
                .and_then(|r| super::commands::resource(r.resource as *mut c_void))
                .map(|r| r.address)
        };
        // SAFETY: the title's depth handle, or null.
        let depth = unsafe { depth_handle.as_ref() }.copied().and_then(|h| written(h, DSV));
        super::feeds::nearest(handles.iter().filter_map(|&h| written(h, RTV)).chain(depth))
    } else {
        None
    };
    let (diag_targets, diag_depth) = if super::frame_diag::armed() {
        let host = |h: u64, kind: u32| {
            // SAFETY: a view descriptor in title memory, read once above.
            unsafe { ViewRecord::read(h, kind) }
                .filter(|r| !r.is_null())
                .and_then(|r| super::commands::resource(r.resource as *mut c_void))
                .map(|r| r.host().as_raw() as usize)
        };
        // SAFETY: as above.
        let d = unsafe { depth_handle.as_ref() }.copied().and_then(|h| host(h, DSV));
        (handles.iter().filter_map(|&h| host(h, RTV)).collect(), d)
    } else {
        (Vec::new(), None)
    };
    rec(p).draw_state(|s| (s.targets, s.depth, s.feeds, s.diag_targets, s.diag_depth) = (targets, depth, feeds, diag_targets, diag_depth));
}

/// `D3D12_INDEX_BUFFER_VIEW` as the title gives it: at its console address.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct IndexView {
    pub address: u64,
    pub bytes: u32,
    pub format: u32,
}

unsafe extern "system" fn set_index_buffer(p: *mut Com<GraphicsList>, view: *const IndexView) {
    let _scope = owner_scope(Owner::GpuObjects);
    // SAFETY: the title's view, or null for none.
    let Some(v) = (unsafe { view.as_ref() }).copied() else { return rec(p).draw_state(|s| s.index = None) };
    const SITE: &str = "command list::IASetIndexBuffer";
    let rec = rec(p);
    let bytes = match super::resource::buffer_at(v.address) {
        Some(r) => u64::from(v.bytes).min(r.inner.desc.Width - (v.address - r.inner.address)),
        None => u64::from(v.bytes),
    };
    let host = match super::commands::host_spans(rec, v.address, bytes.max(1), false) {
        Ok((pieces, chunk)) if pieces.len() == 1 => {
            let (host, at, _) = &pieces[0];
            rec.record_holding(chunk, |_| ());
            // SAFETY: a live host buffer.
            let base = unsafe { host.GetGPUVirtualAddress() };
            Some(D3D12_INDEX_BUFFER_VIEW { BufferLocation: base + at, SizeInBytes: bytes as u32, Format: DXGI_FORMAT(v.format as i32) })
        }
        Ok((pieces, _)) if pieces.is_empty() => {
            failed(E_INVALIDARG, SITE, || format!("p = {p:?}, view = {v:?}: no title memory is mapped under the indices"));
            None
        }
        Ok(_) => {
            failed(E_NOTIMPL, SITE, || format!("p = {p:?}, view = {v:?}: the indices run across runs of title memory"));
            None
        }
        Err(why) => {
            failed(E_INVALIDARG, SITE, || format!("p = {p:?}, view = {v:?}: {why}"));
            None
        }
    };
    rec.draw_state(|s| s.index = host);
}

/// `D3D12_VERTEX_BUFFER_VIEW`, at its console address.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VertexView {
    pub address: u64,
    pub bytes: u32,
    pub stride: u32,
}

unsafe extern "system" fn set_vertex_buffers(p: *mut Com<GraphicsList>, start: u32, count: u32, views: *const VertexView) {
    let _scope = owner_scope(Owner::GpuObjects);
    if start.saturating_add(count) > VERTEX_BUFFER_SLOTS {
        failed(E_INVALIDARG, "command list::IASetVertexBuffers", || {
            format!("p = {p:?}, slots {start}..{}: past the {VERTEX_BUFFER_SLOTS} input-assembler slots", start.saturating_add(count))
        });
        return;
    }
    let given = items(count, views);
    rec(p).draw_state(|s| {
        for k in 0..count as usize {
            s.vertex_buffers[start as usize + k] = given.get(k).map_or([0; 4], |v| vertex_buffer(v.address, v.bytes, v.stride));
        }
    });
}

pub(super) fn draw_with(
    p: *mut Com<GraphicsList>,
    site: &'static str,
    start_instance: u32,
    first_vertex: i32,
    mesh: bool,
    issue: impl FnOnce(&ID3D12GraphicsCommandList),
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Draw);
    match rec(p).draw(start_instance, first_vertex, mesh, issue) {
        Ok(()) => {
            super::activity::add(super::activity::Count::Draw, 1);
            if mesh {
                super::activity::add(super::activity::Count::MeshDraw, 1);
            }
        }
        Err((super::compile::COMPILING, _)) => {}
        Err((super::compile::RAYS_OFF, _)) => {
            super::pipeline_stats::STATS.rays_skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Err((hr, why)) => {
            super::activity::add(super::activity::Count::DrawDropped, 1);
            failed(hr, site, || format!("p = {p:?}: {why}; the draw is dropped"));
        }
    }
}

unsafe extern "system" fn draw_instanced(p: *mut Com<GraphicsList>, vertices: u32, instances: u32, start_vertex: u32, start_instance: u32) {
    // SAFETY: a recording host list.
    let issue = |l: &ID3D12GraphicsCommandList| unsafe { l.DrawInstanced(vertices, instances, start_vertex, start_instance) };
    draw_with(p, "command list::DrawInstanced", start_instance, start_vertex as i32, false, issue);
}

unsafe extern "system" fn draw_indexed_instanced(
    p: *mut Com<GraphicsList>,
    indices: u32,
    instances: u32,
    start_index: u32,
    base_vertex: i32,
    start_instance: u32,
) {
    // SAFETY: a recording host list.
    let issue =
        |l: &ID3D12GraphicsCommandList| unsafe { l.DrawIndexedInstanced(indices, instances, start_index, base_vertex, start_instance) };
    draw_with(p, "command list::DrawIndexedInstanced", start_instance, base_vertex, false, issue);
}

/// The most groups the host's `DispatchMesh` takes in a row (`D3D12_MS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION`).
const MESH_GROUPS_IN_A_ROW: u64 = 65535;

/// Why the host can't run a translated mesh shader, asked once (the process has one host device): it needs mesh
/// shaders (`D3D12_OPTIONS7`), and waves of 32 lanes alone (`D3D12_OPTIONS1`), since a mesh shader can't ask for its
/// wave size and the translator builds console waves on host waves of 32.
fn mesh_refused(device: &ID3D12Device) -> Option<&'static str> {
    static WHY: OnceLock<Option<&'static str>> = OnceLock::new();
    *WHY.get_or_init(|| {
        let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        // SAFETY: a valid device and the feature's own structure.
        let meshes = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, (&raw mut o7).cast(), size_of_val(&o7) as u32) }
            .is_ok_and(|()| o7.MeshShaderTier.0 >= D3D12_MESH_SHADER_TIER_1.0);
        if !meshes {
            return Some("the host has no mesh shaders");
        }
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        // SAFETY: as above.
        let lanes = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32) }
            .map(|()| (o1.WaveLaneCountMin, o1.WaveLaneCountMax));
        (lanes != Ok((32, 32))).then_some("the host may run a mesh shader in waves other than 32 lanes")
    })
}

/// `DispatchMesh(x, y, z)`: the mesh pipeline's groups, issued as one row of `x * y * z` host groups, since the
/// translated program takes its console group's index from `SV_GroupID.x` (the console numbers a mesh dispatch's
/// groups flat, and its programs work out any group coordinates themselves). More groups than one row holds are
/// dropped by name.
unsafe extern "system" fn dispatch_mesh(p: *mut Com<GraphicsList>, x: u32, y: u32, z: u32) {
    let groups = u64::from(x) * u64::from(y) * u64::from(z);
    mesh_row(p, "command list::DispatchMesh", groups, || format!("groups = {x} x {y} x {z}"));
}

/// `DispatchMeshX(groups, flags, indirect arguments, payload)`: the console's own mesh dispatch, its groups already
/// one row, issued as [`dispatch_mesh`] issues `(groups, 1, 1)`. Its indirect form (an arguments address) and an
/// amplification payload address are refused by name, since neither's layout is known; the flags are kept on no
/// host call (what their bits ask is unknown) and named with any refusal.
///
/// Provenance: the argument order is the one two separate GPL-3.0-or-later Cores give for this slot, the larp
/// family's (`larp-frontier`, `crates/larp-gpu/src/list.rs`) and the removed XCL Core in this repository's history
/// (`987651c1`, `crates/xcl/src/hle/d3d12x/bind.rs`); no code is taken from either.
unsafe extern "system" fn dispatch_mesh_x(p: *mut Com<GraphicsList>, groups: u32, flags: u64, arguments: u64, payload: u64) {
    const SITE: &str = "command list::DispatchMeshX";
    let refused = match (arguments, payload) {
        (0, 0) => None,
        (a, _) if a != 0 => Some(format!("the indirect form, arguments at {a:#x}, isn't built")),
        (_, d) => Some(format!("an amplification payload at {d:#x} isn't built")),
    };
    if let Some(why) = refused {
        super::activity::add(super::activity::Count::DrawDropped, 1);
        failed(E_NOTIMPL, SITE, || format!("p = {p:?}, groups = {groups}, flags = {flags:#x}: {why}; the dispatch is dropped"));
        return;
    }
    mesh_row(p, SITE, u64::from(groups), || format!("groups = {groups}, flags = {flags:#x}"));
}

/// Issues `groups` mesh groups as one row of host groups, or drops them by name at `site`: on a host that can't run a
/// translated mesh shader, or past the one row the host takes.
fn mesh_row(p: *mut Com<GraphicsList>, site: &'static str, groups: u64, inputs: impl Fn() -> String) {
    let refused = match mesh_refused(&rec(p).device().inner.gpu.device) {
        Some(why) => Some(why.to_string()),
        None if groups > MESH_GROUPS_IN_A_ROW => {
            Some(format!("{groups} groups, past the {MESH_GROUPS_IN_A_ROW} one row of host groups holds"))
        }
        None => None,
    };
    if let Some(why) = refused {
        super::activity::add(super::activity::Count::DrawDropped, 1);
        failed(E_NOTIMPL, site, || format!("p = {p:?}, {}: {why}; the dispatch is dropped", inputs()));
        return;
    }
    let issue = |l: &ID3D12GraphicsCommandList| match l.cast::<ID3D12GraphicsCommandList6>() {
        // SAFETY: a recording host list with a mesh pipeline set, on a host with mesh shaders.
        Ok(l6) => unsafe { l6.DispatchMesh(groups as u32, 1, 1) },
        Err(e) => {
            failed(e.code().0, site, || format!("p = {p:?}: the host list has no DispatchMesh; the dispatch is dropped"));
        }
    };
    draw_with(p, site, 0, 0, true, issue);
}

/// Where the host's `ExecuteIndirect` reads bytes of a title buffer from: the one host buffer holding them all, or a
/// gather buffer of the list's allocator they are first copied into from the host buffers holding them in turn, and
/// for a mesh dispatch's arguments then flattened there ([`Flatten`]).
pub(super) enum Source {
    Direct(ID3D12Resource, u64),
    Gathered { into: Gathered, pieces: Vec<(ID3D12Resource, u64, u64)>, state: D3D12_RESOURCE_STATES, flatten: Option<(Flatten, u32, u32)> },
}

/// Host states that write: a buffer in one leaves it for `COPY_SOURCE` to be copied from, rather than adding it.
const WRITE_STATES: i32 = 0x4 | 0x8 | 0x10 | 0x100 | 0x400 | 0x1000;

/// What [`Source::plan`] found: the one host buffer holding the bytes, or the pieces to gather and the room they need.
pub(super) enum Plan {
    Direct(ID3D12Resource, u64),
    Gather { pieces: Vec<(ID3D12Resource, u64, u64)>, state: D3D12_RESOURCE_STATES, room: u64, flatten: Option<(Flatten, u32, u32)> },
}

/// The bytes `ExecuteIndirect` reads for `max` commands `stride` bytes apart whose own arguments are `bytes` long, out of
/// `available`: every command's stride, as the host's validation counts it, unless the title's buffer ends inside the
/// last command's padding.
fn extent(max: u32, stride: u32, bytes: u64, available: u64) -> (u64, u64) {
    let least = u64::from(max - 1) * u64::from(stride) + bytes;
    let full = (u64::from(max) * u64::from(stride)).max(least);
    (least, if full <= available { full } else { least })
}

impl Source {
    /// Bytes `[at, at + len)` of the title buffer `raw`, as the host reads them for `ExecuteIndirect` (for tests). A buffer on title
    /// memory mapped out of order or following its mapping is several host buffers; bytes that lie in one are read from
    /// it, and bytes across two or more are copied into a gather buffer of `rec`'s allocator first.
    #[cfg(test)]
    pub(super) fn of(rec: &Recorder, raw: *mut c_void, at: u64, len: u64) -> Result<Source, String> {
        let plan = Source::plan(rec, raw, at, (len, len), None, false)?;
        Ok(Source::ready(rec, vec![plan])?.remove(0))
    }

    /// The arguments of `commands` indirect mesh dispatches `stride` bytes apart at `at` in the title buffer `raw`,
    /// always copied into a gather buffer and flattened there into the one row of groups `DispatchMesh` issues.
    #[cfg(test)]
    pub(super) fn mesh(rec: &Recorder, raw: *mut c_void, at: u64, commands: u32, stride: u32) -> Result<Source, String> {
        let plan = Source::plan_mesh(rec, raw, at, commands, stride)?;
        Ok(Source::ready(rec, vec![plan])?.remove(0))
    }

    /// [`Source::mesh`]'s plan.
    pub(super) fn plan_mesh(rec: &Recorder, raw: *mut c_void, at: u64, commands: u32, stride: u32) -> Result<Plan, String> {
        if commands > u32::from(u16::MAX) * FLATTEN_GROUP {
            return Err(format!("{commands} commands, past the {} one flattening pass takes", u32::from(u16::MAX) * FLATTEN_GROUP));
        }
        let flatten = rec.device().inner.flatten.get_or_init(|| Flatten::new(&rec.device().inner.gpu.device)).clone()?;
        let available = width(raw)?.saturating_sub(at);
        let len = extent(commands, stride, Indirect::DispatchMesh.bytes(), available);
        Source::plan(rec, raw, at, len, Some((flatten, commands, stride)), false)
    }

    /// Where the host reads `len.1` bytes at `at` of the title buffer `raw`, or the first `len.0` when the rest isn't all
    /// mapped: in place when one host buffer holds them all and nothing flattens or `copy` asks for a copy of them,
    /// else gathered from the state `rec`'s own transitions left the buffer in, or else the one its resource keeps.
    pub(super) fn plan(
        rec: &Recorder,
        raw: *mut c_void,
        at: u64,
        len: (u64, u64),
        flatten: Option<(Flatten, u32, u32)>,
        copy: bool,
    ) -> Result<Plan, String> {
        // SAFETY: the title's resource pointer.
        let r = &unsafe { downcast::<Resource>(raw) }.ok_or("not a resource the Core made")?.inner;
        let (least, len) = len;
        if at.checked_add(least).is_none_or(|end| end > r.desc.Width) {
            return Err(format!("{least:#x} bytes at {at:#x} run past its {:#x}", r.desc.Width));
        }
        let covering = |len: u64| Some(r.pieces(at, len)).filter(|p| p.iter().map(|(.., n)| n).sum::<u64>() == len);
        let Some((mut pieces, len)) = covering(len).map(|p| (p, len)).or_else(|| covering(least).map(|p| (p, least))) else {
            return Err(format!("{least:#x} bytes at {at:#x} aren't all mapped"));
        };
        if pieces.len() == 1 && flatten.is_none() && !copy {
            let (host, offset, _) = pieces.remove(0);
            return Ok(Plan::Direct(host, offset));
        }
        let state = rec.buffer_state(raw as u64, r.serial).unwrap_or_else(|| queue_state(rec.kind, r.host_state_now()));
        Ok(Plan::Gather { pieces, state, room: len, flatten })
    }

    /// The sources of `plans`, recorded in this order: the gathered ones get their room together, so none is taken
    /// unless all are.
    pub(super) fn ready(rec: &Recorder, plans: Vec<Plan>) -> Result<Vec<Source>, String> {
        let rooms: Vec<u64> = plans.iter().filter_map(|p| if let Plan::Gather { room, .. } = p { Some(*room) } else { None }).collect();
        let mut rooms = match rec.gather(&rooms) {
            Some(Ok(r)) => r.into_iter(),
            Some(Err(e)) => return Err(format!("no gather buffer: {e}")),
            None => return Err("the list is closed".into()),
        };
        plans
            .into_iter()
            .map(|p| match p {
                Plan::Direct(host, offset) => Ok(Source::Direct(host, offset)),
                Plan::Gather { pieces, state, flatten, .. } => {
                    let into = rooms.next().ok_or("a gather room short")?;
                    Ok(Source::Gathered { into, pieces, state, flatten })
                }
            })
            .collect()
    }

    /// Records the copies (and the flattening) a gathered source needs, then gives the buffer and offset the host reads.
    /// Recorded outside a draw or dispatch, since the flattening sets its own pipeline.
    pub(super) fn record(&self, l: &ID3D12GraphicsCommandList) -> (ID3D12Resource, u64) {
        let (into, pieces, state, flatten) = match self {
            Source::Direct(host, offset) => return (host.clone(), *offset),
            Source::Gathered { into, pieces, state, flatten } => (into, pieces, *state, flatten),
        };
        let copying = if state.0 & WRITE_STATES == 0 { state | D3D12_RESOURCE_STATE_COPY_SOURCE } else { D3D12_RESOURCE_STATE_COPY_SOURCE };
        let mut hosts: Vec<&ID3D12Resource> = Vec::new();
        for (host, ..) in pieces {
            if !hosts.contains(&host) {
                hosts.push(host);
            }
        }
        let barrier = crate::d3d::transition;
        let moving = copying != state;
        let mut to: Vec<_> = if moving { hosts.iter().map(|h| barrier(h, state, copying)).collect() } else { Vec::new() };
        if into.before != D3D12_RESOURCE_STATE_COPY_DEST {
            to.push(barrier(&into.buffer, into.before, D3D12_RESOURCE_STATE_COPY_DEST));
        }
        if !to.is_empty() {
            // SAFETY: a recording host list and live buffers.
            unsafe { l.ResourceBarrier(&to) };
        }
        let mut done = into.offset;
        for (host, offset, n) in pieces {
            // SAFETY: as above; the gathered room holds every byte of the pieces in turn.
            unsafe { l.CopyBufferRegion(&into.buffer, done, host, *offset, *n) };
            done += n;
        }
        let read = if flatten.is_some() { D3D12_RESOURCE_STATE_UNORDERED_ACCESS } else { D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT };
        let mut after: Vec<_> = if moving { hosts.iter().map(|h| barrier(h, copying, state)).collect() } else { Vec::new() };
        after.push(barrier(&into.buffer, D3D12_RESOURCE_STATE_COPY_DEST, read));
        // SAFETY: as above.
        unsafe { l.ResourceBarrier(&after) };
        if let Some((pass, commands, stride)) = flatten {
            pass.record(l, &into.buffer, into.offset, *commands, *stride);
            let ready = [barrier(&into.buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT)];
            // SAFETY: as above.
            unsafe { l.ResourceBarrier(&ready) };
        }
        (into.buffer.clone(), into.offset)
    }
}

/// The Core's own compute pass over indirect mesh dispatches' arguments in a gather buffer: each command's group
/// counts `(x, y, z)` become `(x * y * z, 1, 1)`, the one row of host groups [`dispatch_mesh`] issues, or `(0, 1, 1)`,
/// nothing, past the [`MESH_GROUPS_IN_A_ROW`] a row holds.
#[derive(Clone)]
pub struct Flatten {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

/// [`Flatten`]'s program: one thread a command, the arguments at `u0`, the command count and stride in `b0`.
const FLATTEN: &str = r"
RWByteAddressBuffer args : register(u0);
cbuffer Commands : register(b0) { uint commands; uint stride; };
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= commands) return;
    uint at = id.x * stride;
    uint3 g = args.Load3(at);
    uint row = 0;
    if (g.x <= 65535 && g.y <= 65535 && g.z <= 65535 && g.x * g.y <= 65535) row = g.x * g.y * g.z;
    args.Store3(at, uint3(row <= 65535 ? row : 0, 1, 1));
}
";

/// The width of the title buffer `raw`.
fn width(raw: *mut c_void) -> Result<u64, String> {
    // SAFETY: the title's resource pointer.
    Ok(unsafe { downcast::<Resource>(raw) }.ok_or("not a resource the Core made")?.inner.desc.Width)
}

/// [`Flatten`]'s threads in a group, as `FLATTEN` declares.
const FLATTEN_GROUP: u32 = 64;

impl Flatten {
    fn new(device: &ID3D12Device) -> Result<Flatten, String> {
        let _scope = owner_scope(Owner::GpuObjects);
        let cs = crate::shader::compile(FLATTEN, "main", "cs_5_1").map_err(|e| format!("the flattening program: {e}"))?;
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 2 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: params.len() as u32, pParameters: params.as_ptr(), ..Default::default() };
        let root = crate::d3d::root_signature(device, &desc).map_err(|e| format!("the flattening root signature: {e}"))?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a bitwise copy of the root signature without AddRef, alive for this call.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs.as_ptr().cast(), BytecodeLength: cs.len() },
            ..Default::default()
        };
        // SAFETY: every pointer in the description is alive for the call.
        let pipeline = unsafe { device.CreateComputePipelineState(&desc) }.map_err(|e| format!("the flattening pipeline: {e}"))?;
        Ok(Flatten { root, pipeline })
    }

    /// Records the pass over `commands` commands `stride` bytes apart at `offset` in `buffer`, which is in
    /// `UNORDERED_ACCESS`. It leaves the list's compute root signature and pipeline its own; draws and dispatches set
    /// theirs each time.
    fn record(&self, l: &ID3D12GraphicsCommandList, buffer: &ID3D12Resource, offset: u64, commands: u32, stride: u32) {
        // SAFETY: a recording host list; the buffer lives until the allocator's reset, the pass's objects with the device.
        unsafe {
            l.SetComputeRootSignature(&self.root);
            l.SetPipelineState(&self.pipeline);
            l.SetComputeRootUnorderedAccessView(0, buffer.GetGPUVirtualAddress() + offset);
            l.SetComputeRoot32BitConstants(1, 2, [commands, stride].as_ptr().cast(), 0);
            l.Dispatch(commands.div_ceil(FLATTEN_GROUP), 1, 1);
        }
    }
}

/// `ExecuteIndirect(signature, max commands, arguments, offset, count buffer, offset)`: a single draw, indexed draw,
/// dispatch or mesh dispatch per command, run as the host's own with the pipeline set bound as for a direct one. Each
/// command's own first instance and first vertex stay in GPU memory, so `b1` gives 0 for both: a vertex program's
/// vertex index and its per-instance fetches read as if the command started at vertex and instance 0. The arguments
/// and the count are read wherever the title's buffers hold them, and a mesh dispatch's arguments are flattened into
/// one row of groups first, as [`dispatch_mesh`] issues them ([`Source`]). Dispatches' and draws' arguments and count are
/// copied and checked by the indirect guard first ([`super::clamp`]); a mesh dispatch's rows are capped by the flattening.
unsafe extern "system" fn execute_indirect(
    p: *mut Com<GraphicsList>,
    signature: *mut c_void,
    max: u32,
    arguments: *mut c_void,
    at: u64,
    count: *mut c_void,
    count_at: u64,
) {
    let _cpu = crate::cpu_times::time(crate::cpu_times::Call::Indirect);
    const SITE: &str = "command list::ExecuteIndirect";
    let _scope = owner_scope(Owner::GpuObjects);
    let inputs =
        || format!("p = {p:?}, signature = {signature:?}, max = {max}, arguments = {arguments:?}+{at:#x}, count = {count:?}+{count_at:#x}");
    // SAFETY: the title's signature pointer.
    let Some(s) = (unsafe { ComPtr::<CommandSignature>::from_title(signature) }) else {
        failed(E_INVALIDARG, SITE, || format!("{}: not a command signature the Core made", inputs()));
        super::activity::add(super::activity::Count::IndirectDropped, 1);
        return;
    };
    let kind = match s.inner.indirect() {
        Ok(k) => k,
        Err(why) => {
            failed(E_NOTIMPL, SITE, || format!("{}: {why}; the commands are dropped", inputs()));
            super::activity::add(super::activity::Count::IndirectDropped, 1);
            return;
        }
    };
    if max == 0 {
        return;
    }
    let host = match s.inner.host() {
        Ok(h) => h,
        Err(hr) => {
            failed(hr, SITE, || format!("{}: the host refused the command signature", inputs()));
            super::activity::add(super::activity::Count::IndirectDropped, 1);
            return;
        }
    };
    let rec = rec(p);
    if kind == Indirect::DispatchMesh
        && let Some(why) = mesh_refused(&rec.device().inner.gpu.device)
    {
        failed(E_NOTIMPL, SITE, || format!("{}: {why}; the commands are dropped", inputs()));
        super::activity::add(super::activity::Count::IndirectDropped, 1);
        return;
    }
    let guard = (kind != Indirect::DispatchMesh).then(super::clamp::budget).flatten().and_then(|budget| {
        let device = &rec.device().inner;
        match device.clamp.get_or_init(|| super::clamp::Pass::new(&device.gpu.device)) {
            Ok(pass) => Some((pass, budget)),
            Err(why) => {
                failed(E_NOTIMPL, SITE, || format!("{why}; indirect calls run unguarded"));
                None
            }
        }
    });
    let copy = guard.is_some();
    // SAFETY: the title's resource pointers, which the planning below finds to be the Core's.
    let address = |raw: *mut c_void, at: u64| unsafe { downcast::<Resource>(raw) }.map(|r| r.inner.address + at);
    let draw_guard = guard.filter(|_| kind != Indirect::Dispatch).map(|(pass, budget)| {
        let call = super::call_times::Call::new(super::call_times::Kind::Draw, rec.programs());
        let args = address(arguments, at).unwrap_or(0);
        (pass, budget, rec.allocator(), super::clamp::Checked { call, args, threads: 1, shape: super::clamp::Shape::Draw })
    });
    let args = match kind {
        Indirect::DispatchMesh => Source::plan_mesh(rec, arguments, at, max, s.inner.stride),
        _ => width(arguments)
            .and_then(|w| Source::plan(rec, arguments, at, extent(max, s.inner.stride, kind.bytes(), w.saturating_sub(at)), None, copy)),
    };
    let args = match args {
        Ok(a) => a,
        Err(why) => {
            failed(E_NOTIMPL, SITE, || format!("{}: the arguments: {why}; the commands are dropped", inputs()));
            super::activity::add(super::activity::Count::IndirectDropped, 1);
            return;
        }
    };
    let counted = match (!count.is_null()).then(|| Source::plan(rec, count, count_at, (4, 4), None, copy)).transpose() {
        Ok(c) => c,
        Err(why) => {
            failed(E_NOTIMPL, SITE, || format!("{}: the count: {why}; the commands are dropped", inputs()));
            super::activity::add(super::activity::Count::IndirectDropped, 1);
            return;
        }
    };
    // A call its bind will skip while its pipeline compiles takes no gather room and runs none of its gathers; should
    // the pipeline be done by the bind, that one call is skipped all the same.
    let recorded = if rec.may_issue(kind != Indirect::Dispatch) {
        let counting = counted.is_some();
        let mut sources = match Source::ready(rec, std::iter::once(args).chain(counted).collect()) {
            Ok(s) => s.into_iter(),
            Err(why) => {
                failed(E_NOTIMPL, SITE, || format!("{}: {why}; the commands are dropped", inputs()));
                super::activity::add(super::activity::Count::IndirectDropped, 1);
                return;
            }
        };
        let (Some(args), counted) = (sources.next(), sources.next().filter(|_| counting)) else { return };
        let copying = |l: &ID3D12GraphicsCommandList| {
            let a = args.record(l);
            let c = counted.as_ref().map_or((None, 0), |c| {
                let (b, at) = c.record(l);
                (Some(b), at)
            });
            if let Some((pass, budget, Some(allocator), checked)) = &draw_guard {
                let records = super::clamp::Records {
                    args: (&a.0, a.1),
                    count: c.0.as_ref().map(|b| (b, c.1)),
                    commands: max,
                    stride: s.inner.stride,
                    budget: *budget,
                    predicate: None,
                };
                let gpu = &rec.device().inner.gpu.device;
                allocator.inner.clamps.lock().unwrap_or_else(|e| e.into_inner()).record(gpu, pass, l, *checked, &records);
            }
            (a, c)
        };
        let gather = match (&args, &counted) {
            (Source::Gathered { flatten: Some(_), .. }, _) => super::call_times::Kind::Flatten,
            (Source::Gathered { .. }, _) | (_, Some(Source::Gathered { .. })) => super::call_times::Kind::Gather,
            _ => super::call_times::Kind::InPlace,
        };
        let recorded = if guard.is_some() { rec.record_lifted_as(gather, copying) } else { rec.record_as(gather, copying) };
        let Some(recorded) = recorded else { return };
        Some(recorded)
    } else {
        None
    };
    let mark = crate::removed::marks().then(|| {
        let programs: Vec<String> = rec.programs().iter().map(|p| format!("{:016x}/{}", p.id, p.dwords)).collect();
        format!(
            "ExecuteIndirect {kind:?} of {}, at most {max} records of {} bytes at {:#x}, count at {:#x}",
            programs.join("+"),
            s.inner.stride,
            address(arguments, at).unwrap_or(0),
            (!count.is_null()).then(|| address(count, count_at)).flatten().unwrap_or(0)
        )
    });
    // SAFETY: a recording host list; the buffers are the title's, live until the GPU is done with them, or the
    // allocator's, kept until it is reset.
    let issue = |l: &ID3D12GraphicsCommandList| {
        if let Some(((a, a_at), (c, c_at))) = &recorded {
            if let Some(text) = &mark {
                crate::removed::mark(l, text);
            }
            unsafe { l.ExecuteIndirect(&host, max, a, *a_at, c.as_ref(), *c_at) }
        }
    };
    match kind {
        Indirect::Draw | Indirect::DrawIndexed => draw_with(p, SITE, 0, 0, false, issue),
        Indirect::DispatchMesh => draw_with(p, SITE, 0, 0, true, issue),
        Indirect::Dispatch => match rec.dispatch_prepared(
            |l, allocator, call, threads, predicate| {
                let (Some((pass, budget)), Some(((a, a_at), (c, c_at)))) = (guard, &recorded) else { return };
                let checked = super::clamp::Checked {
                    call,
                    args: address(arguments, at).unwrap_or(0),
                    threads: threads.iter().product(),
                    shape: super::clamp::Shape::Dispatch,
                };
                let records = super::clamp::Records {
                    args: (a, *a_at),
                    count: c.as_ref().map(|c| (c, *c_at)),
                    commands: max,
                    stride: s.inner.stride,
                    budget,
                    predicate,
                };
                let gpu = &rec.device().inner.gpu.device;
                allocator.clamps.lock().unwrap_or_else(|e| e.into_inner()).record(gpu, pass, l, checked, &records);
            },
            |l, _| {
                issue(l);
                super::call_times::Shape::Indirect {
                    args: address(arguments, at).unwrap_or(0),
                    max,
                    count: (!count.is_null()).then(|| address(count, count_at)).flatten(),
                    held: None,
                    counted: None,
                }
            },
        ) {
            Ok(()) => super::activity::add(super::activity::Count::Dispatch, 1),
            Err((super::compile::COMPILING, _)) => {}
            Err((super::compile::RAYS_OFF, _)) => {
                super::pipeline_stats::STATS.rays_skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Err((hr, why)) => {
                super::activity::add(super::activity::Count::DispatchDropped, 1);
                failed(hr, SITE, || format!("p = {p:?}: {why}; the dispatch is dropped"));
            }
        },
    }
}

/// The graphics list's draw methods.
pub fn graphics() -> Vec<(&'static str, usize)> {
    vec![
        ("IASetPrimitiveTopology", set_topology as *const () as usize),
        ("RSSetViewports", set_viewports as *const () as usize),
        ("RSSetScissorRects", set_scissors as *const () as usize),
        ("OMSetBlendFactor", set_blend_factor as *const () as usize),
        ("OMSetStencilRef", set_stencil_ref as *const () as usize),
        ("SetViewInstanceMask", set_view_instance_mask as *const () as usize),
        ("OMSetDepthBoundsX", set_depth_bounds as *const () as usize),
        ("SetSamplePositions", set_sample_positions as *const () as usize),
        ("OMSetDepthBounds", set_depth_bounds as *const () as usize),
        ("OMSetFrontAndBackStencilRef", set_front_and_back_stencil_ref as *const () as usize),
        ("OMSetSampleMaskX", set_sample_mask as *const () as usize),
        ("SetPixelShaderDepthForceZOrderX", set_pixel_shader_depth_force_z_order as *const () as usize),
        ("OMSetRenderTargets", set_render_targets as *const () as usize),
        ("IASetIndexBuffer", set_index_buffer as *const () as usize),
        ("IASetVertexBuffers", set_vertex_buffers as *const () as usize),
        ("DrawInstanced", draw_instanced as *const () as usize),
        ("DispatchMesh", dispatch_mesh as *const () as usize),
        ("DispatchMeshX", dispatch_mesh_x as *const () as usize),
        ("DrawIndexedInstanced", draw_indexed_instanced as *const () as usize),
        ("ExecuteIndirect", execute_indirect as *const () as usize),
    ]
}
