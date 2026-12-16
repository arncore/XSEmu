//! The console's D3D12 (`d3d12_xs.dll`) on the host's D3D12: the objects a title gets, in the
//! console's layouts (docs/core/ARCHITECTURE.md, section 6). [`abi`] holds the interface tables,
//! [`com`] the object model they share; the classes and the entry points are Windows code.
//!
//! The kernel binds a title's `d3d12_xs` imports to [`exports`]: functions, and the interface IIDs,
//! which titles import as data.

pub mod abi;
pub mod activity;
#[cfg(windows)]
mod allocator;
#[cfg(windows)]
mod arguments;
#[cfg(windows)]
mod barrier;
pub mod binder;
pub mod bindless;
pub mod binds;
pub mod call_times;
pub mod capture;
pub mod clamp;
#[cfg(windows)]
mod code;
pub mod com;
#[cfg(windows)]
mod commands;
pub mod compile;
pub mod compute;
#[cfg(windows)]
mod descriptors;
#[cfg(windows)]
mod device;
#[cfg(windows)]
mod draw;
#[cfg(windows)]
mod dxgi;
#[cfg(windows)]
mod entry;
pub mod failures;
pub mod feeds;
#[cfg(windows)]
mod fence;
#[cfg(windows)]
mod fill;
#[cfg(windows)]
mod frame;
#[cfg(windows)]
pub mod frame_diag;
pub mod frame_image;
pub mod graphics;
#[cfg(windows)]
pub mod heaps;
pub mod labels;
#[cfg(windows)]
mod list;
#[cfg(windows)]
pub(crate) mod mirror;
pub mod pacing;
#[cfg(windows)]
mod pageables;
pub mod pages;
#[cfg(windows)]
mod pipeline;
pub mod pipeline_cache;
pub mod pipeline_stats;
pub mod planes;
pub mod probe;
#[cfg(windows)]
mod queue;
pub mod rawviews;
pub mod record;
#[cfg(windows)]
mod renderpass;
#[cfg(windows)]
mod resource;
pub mod retire;
pub mod rootsig;
pub mod serialized;
#[cfg(windows)]
mod signature;
pub mod small;
pub mod states;
#[cfg(all(test, windows))]
mod testing;
pub mod tiles;
#[cfg(windows)]
mod timing;
pub mod translate;
pub mod untile;
pub mod untile_gpu;
pub mod views;

#[cfg(windows)]
pub use entry::{install, set_place, set_title_gdk};
#[cfg(windows)]
pub use fence::signal_from_cpu as signal_fence;
#[cfg(windows)]
pub use frame::{Plane, ScreenFrame};
#[cfg(windows)]
pub use pipeline::warm;
#[cfg(windows)]
pub use queue::presents;
#[cfg(windows)]
pub use resource::set_window;

/// What the title presents, for the Core's presenter: its frames in order behind their host
/// fences, and the flips it reports back to the title's frame pacing.
#[cfg(windows)]
pub mod screen {
    use std::time::Duration;

    use super::ScreenFrame;
    use super::entry::device;

    /// The newest frame the title presented, waiting up to `timeout`; none before the title has
    /// a device.
    pub fn next(timeout: Duration) -> Option<ScreenFrame> {
        let until = std::time::Instant::now() + timeout;
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            match device() {
                Some(d) => return d.inner.frames.next(left),
                None if left.is_zero() => return None,
                None => std::thread::sleep(left.min(Duration::from_millis(5))),
            }
        }
    }

    /// The presenter showed the frame with `token`.
    pub fn flipped(token: u64) {
        if let Some(d) = device() {
            d.inner.frames.flipped(token);
        }
    }

    /// The display's refresh rate, for the title's vblank events; false before the title has a
    /// device to give it to.
    pub fn set_refresh(hz: f32) -> bool {
        match device() {
            Some(d) => {
                d.inner.frames.set_refresh(hz);
                true
            }
            None => false,
        }
    }
}

/// One function or data symbol the Core answers for a console module.
#[derive(Clone, Copy, Debug)]
pub struct Export {
    pub module: &'static str,
    pub name: &'static str,
    pub address: u64,
}

static FILL_PLANS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Sets `gpu.fill_plans`: whether fills from now on plan a texture from its description's layout, made once and
/// shared, instead of laying out its description at every fill.
pub fn set_fill_plans(on: bool) {
    FILL_PLANS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether fills plan from shared layouts (`gpu.fill_plans`).
pub fn fill_plans() -> bool {
    FILL_PLANS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Everything the Core answers for `d3d12_xs`: the entry points (Windows) and the IIDs.
pub fn exports() -> Vec<Export> {
    let iids = abi::IID_EXPORTS.iter().map(|&(name, guid)| Export { module: "d3d12_xs", name, address: guid as *const abi::Guid as u64 });
    #[cfg(windows)]
    let functions = entry::functions();
    #[cfg(not(windows))]
    let functions = Vec::new();
    functions.into_iter().chain(iids).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iid_exports_point_at_their_guids() {
        let e = exports();
        let device = e.iter().find(|x| x.name == "IID_ID3D12Device").unwrap();
        // SAFETY: the address is a static GUID.
        assert_eq!(unsafe { *(device.address as *const abi::Guid) }, abi::IID_DEVICE);
        assert!(e.iter().all(|x| x.module == "d3d12_xs"));
    }
}
