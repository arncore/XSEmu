//! Render passes (`BeginRenderPass`, `EndRenderPass`) on the Core's own calls. A pass is its targets set, the clears
//! its beginning accesses ask for, and the resolves its ending accesses ask for done at its end: the work a host
//! render pass does on a GPU that doesn't keep targets on chip, which the PC's runtime itself falls back to. The
//! descriptors are the PC's layouts; their resources are the console's objects.
//!
//! A suspending pass keeps its resolves for the pass that resumes it, and a resuming pass doesn't clear again. Keeping
//! what a discard allows to be lost is always allowed, so discards do nothing. Preserve-local accesses keep as
//! preserve does.

use std::ffi::c_void;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use xsemu_telemetry::Owner;
use xsemu_telemetry::alloc::owner_scope;

use super::com::{Com, E_INVALIDARG};
use super::commands::{Barrier, clear_dsv, clear_rtv, rec, resolve_subresource_region, resource_barrier};
use super::failures;
use super::list::GraphicsList;

const SITE: &str = "ID3D12GraphicsCommandList::BeginRenderPass";

/// The resource states a target is in during a pass, as the console numbers them.
const RENDER_TARGET: u32 = 0x4;
const DEPTH_WRITE: u32 = 0x10;
const RESOLVE_SOURCE: u32 = 0x2000;

/// One ending resolve: the title's resources by pointer, their subresources, and the state the source is in.
#[derive(Clone, Debug)]
pub struct Resolve {
    src: usize,
    dst: usize,
    subresources: Vec<D3D12_RENDER_PASS_ENDING_ACCESS_RESOLVE_SUBRESOURCE_PARAMETERS>,
    format: u32,
    mode: D3D12_RESOLVE_MODE,
    state: u32,
}

/// What the open pass does at its end.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    resolves: Vec<Resolve>,
    suspending: bool,
}

/// The pointer an access's resource field holds, without taking a reference.
fn raw(r: &std::mem::ManuallyDrop<Option<ID3D12Resource>>) -> usize {
    // SAFETY: a pointer-sized field read as its bits.
    unsafe { std::mem::transmute_copy::<_, usize>(r) }
}

/// The ending resolve `end` asks for, if it is one, with `state` the source's state in the pass.
fn resolve_of(end: &D3D12_RENDER_PASS_ENDING_ACCESS, state: u32) -> Result<Option<Resolve>, String> {
    if end.Type != D3D12_RENDER_PASS_ENDING_ACCESS_TYPE_RESOLVE {
        return Ok(None);
    }
    // SAFETY: the union's resolve member, which the type names.
    let r = unsafe { &end.Anonymous.Resolve };
    let (src, dst) = (raw(&r.pSrcResource), raw(&r.pDstResource));
    if src == 0 || dst == 0 || (r.SubresourceCount > 0 && r.pSubresourceParameters.is_null()) {
        return Err(format!("a resolve from {src:#x} to {dst:#x} with {} subresources and no parameters", r.SubresourceCount));
    }
    let subresources = if r.SubresourceCount == 0 {
        Vec::new()
    } else {
        // SAFETY: the title's `SubresourceCount` parameters.
        unsafe { std::slice::from_raw_parts(r.pSubresourceParameters, r.SubresourceCount as usize) }.to_vec()
    };
    Ok(Some(Resolve { src, dst, subresources, format: r.Format.0 as u32, mode: r.ResolveMode, state }))
}

/// `BeginRenderPass(count, targets, depth, flags)`.
unsafe extern "system" fn begin_render_pass(
    p: *mut Com<GraphicsList>,
    count: u32,
    targets: *const D3D12_RENDER_PASS_RENDER_TARGET_DESC,
    depth: *const D3D12_RENDER_PASS_DEPTH_STENCIL_DESC,
    flags: D3D12_RENDER_PASS_FLAGS,
) {
    let _scope = owner_scope(Owner::GpuObjects);
    let targets: &[D3D12_RENDER_PASS_RENDER_TARGET_DESC] = if count == 0 || targets.is_null() {
        &[]
    } else {
        // SAFETY: the title's `count` target descriptions.
        unsafe { std::slice::from_raw_parts(targets, count as usize) }
    };
    // SAFETY: the title's depth description, or null.
    let depth = unsafe { depth.as_ref() };
    let mut resolves = Vec::new();
    for t in targets {
        match resolve_of(&t.EndingAccess, RENDER_TARGET) {
            Ok(r) => resolves.extend(r),
            Err(e) => {
                failures::failed(E_INVALIDARG, SITE, || e);
                return;
            }
        }
    }
    if let Some(d) = depth {
        for end in [&d.DepthEndingAccess, &d.StencilEndingAccess] {
            match resolve_of(end, DEPTH_WRITE) {
                Ok(r) => resolves.extend(r),
                Err(e) => {
                    failures::failed(E_INVALIDARG, SITE, || e);
                    return;
                }
            }
        }
    }

    let handles: Vec<u64> = targets.iter().map(|t| t.cpuDescriptor.ptr as u64).collect();
    let depth_handle = depth.map(|d| d.cpuDescriptor.ptr as u64);
    // SAFETY: the targets' handles, and the depth handle or null: OMSetRenderTargets's shape.
    unsafe {
        super::draw::set_render_targets(
            p,
            handles.len() as u32,
            handles.as_ptr(),
            0,
            depth_handle.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
        )
    };

    let resuming = flags.contains(D3D12_RENDER_PASS_FLAG_RESUMING_PASS);
    if !resuming {
        for (t, &h) in targets.iter().zip(&handles) {
            if t.BeginningAccess.Type == D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR {
                // SAFETY: the union's clear member, which the type names.
                let color = unsafe { t.BeginningAccess.Anonymous.Clear.ClearValue.Anonymous.Color };
                // SAFETY: ClearRenderTargetView's shape, on the target's view.
                unsafe { clear_rtv(p, h, &color, 0, std::ptr::null::<RECT>()) };
            }
        }
        if let (Some(d), Some(h)) = (depth, depth_handle) {
            let clears = |b: &D3D12_RENDER_PASS_BEGINNING_ACCESS| b.Type == D3D12_RENDER_PASS_BEGINNING_ACCESS_TYPE_CLEAR;
            let (z, s) = (clears(&d.DepthBeginningAccess), clears(&d.StencilBeginningAccess));
            if z || s {
                // SAFETY: the union's clear members, read only where their type names them.
                let depth_value =
                    if z { unsafe { d.DepthBeginningAccess.Anonymous.Clear.ClearValue.Anonymous.DepthStencil.Depth } } else { 0.0 };
                let stencil_value =
                    if s { unsafe { d.StencilBeginningAccess.Anonymous.Clear.ClearValue.Anonymous.DepthStencil.Stencil } } else { 0 };
                let flags = (if z { D3D12_CLEAR_FLAG_DEPTH.0 } else { 0 } | if s { D3D12_CLEAR_FLAG_STENCIL.0 } else { 0 }) as u32;
                // SAFETY: ClearDepthStencilView's shape, on the depth view.
                unsafe { clear_dsv(p, h, flags, depth_value, stencil_value, 0, std::ptr::null()) };
            }
        }
    }

    let suspending = flags.contains(D3D12_RENDER_PASS_FLAG_SUSPENDING_PASS);
    rec(p).render_pass(|pass| {
        if !resuming {
            pass.resolves.clear();
        }
        pass.resolves.extend(resolves);
        pass.suspending = suspending;
    });
}

/// `EndRenderPass()`: the pass's resolves, unless it is suspended. Each source goes to `RESOLVE_SOURCE` for its
/// resolve and back to its state in the pass; the destination is in `RESOLVE_DEST`, as the title leaves it.
unsafe extern "system" fn end_render_pass(p: *mut Com<GraphicsList>) {
    let _scope = owner_scope(Owner::GpuObjects);
    let resolves = rec(p).render_pass(|pass| if pass.suspending { Vec::new() } else { std::mem::take(&mut pass.resolves) });
    for r in resolves {
        let (src, dst) = (r.src as *mut c_void, r.dst as *mut c_void);
        let there: Vec<Barrier> =
            r.subresources.iter().map(|s| Barrier::transition(src, s.SrcSubresource, r.state, RESOLVE_SOURCE)).collect();
        let back: Vec<Barrier> =
            r.subresources.iter().map(|s| Barrier::transition(src, s.SrcSubresource, RESOLVE_SOURCE, r.state)).collect();
        // SAFETY: the methods' shapes, on the title's resources, alive while its pass is.
        unsafe {
            resource_barrier::<GraphicsList>(p, there.len() as u32, there.as_ptr());
            for s in &r.subresources {
                let mut area = s.SrcRect;
                resolve_subresource_region(p, dst, s.DstSubresource, s.DstX, s.DstY, src, s.SrcSubresource, &mut area, r.format, r.mode);
            }
            resource_barrier::<GraphicsList>(p, back.len() as u32, back.as_ptr());
        }
    }
}

pub fn graphics() -> Vec<(&'static str, usize)> {
    vec![("BeginRenderPass", begin_render_pass as *const () as usize), ("EndRenderPass", end_render_pass as *const () as usize)]
}
