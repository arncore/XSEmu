// Ported from TuxBox (https://github.com/brcly/TuxBox) at c1139ab, `runtime/xg-layout/src/lib.rs`,
// licensed under the Apache License, Version 2.0 (http://www.apache.org/licenses/LICENSE-2.0).
// Changed for XSEmu on 2026-12-03: HRESULTs and paths for the Core; module docs, the HRESULT
// constants and `Layout::of_plane` added; the crate-level lint attributes dropped.
// Part of XSEmu, GPL-3.0-or-later; see THIRD_PARTY.md.
//! The console's texture layouts, as its `xg_xs` library computes them: where each mip, slice
//! and element of a texture sits in title memory, for the description families checked byte for
//! byte against the console's library. Anything else is refused (`E_NOTIMPL`), never guessed.
//! Plain Rust: the `xg_xs` exports ([`crate::xg`]) and, later, GPU detiling read these tables.
//!
//! [`Surface`] is a whole texture under a hardware version: its layout, an element's byte offset
//! ([`Surface::element_offset`]), a whole mip's ([`Surface::mip_addresses`]) and the swizzle
//! pattern. [`Plane`] is one plane's placement and [`Layout`] the whole `XG_RESOURCE_LAYOUT`
//! (0x1B40 bytes); [`DepthStencil`] holds the depth and stencil planes with their HTILE.
mod addresses;
mod element;
mod pattern;
mod reserved;
mod tiled;
mod volume;

mod depth;
mod msaa_color;
mod surface;
#[cfg(test)]
mod tests;
pub use addresses::{MipAddresses, Terms};
pub use depth::DepthStencil;
pub use pattern::SwizzlePatternInfo;
pub use reserved::{TileAt, Tiling};
pub use surface::{Coordinate, Element, Hardware, Surface};

/// `HRESULT`s the layout functions return.
pub const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
pub const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;

// Offsets are u64 and index usize without loss on the 64-bit hosts the Core runs on.
const _: () = assert!(usize::BITS == 64);

const MAX_MIPS: usize = 15;
const LINEAR: u32 = 256;
const TILE_4K: u32 = 261;

/// The swizzle mode `XG_MIPLEVEL_LAYOUT` reports for a level. The calculator
/// stores internal markers for a microtiled mip tail and for the 64 KiB
/// profiles, which are not ABI modes.
fn abi_swizzle_mode(alignment: u64, swizzle: u32) -> u32 {
    match swizzle {
        1 if alignment != 256 => 5,
        2 if alignment == 65536 => 10,
        3 => 27,
        other => other,
    }
}

/// Pack the `MipTailOffsetElements` bitfield: 11 bits of X, 11 of Y, 10 of Z.
fn tail_offset_bits(x: u32, y: u32, z: u32) -> u32 {
    (x & 0x7ff) | ((y & 0x7ff) << 11) | ((z & 0x3ff) << 22)
}

/// Element position of a mip image inside the shared 4 KiB mip tail.
/// The console fills `MipTailOffsetElements` even though the byte offset
/// already identifies the same image.
fn tail_offset_4k(index: u32, tile_width: u32, tile_height: u32) -> u32 {
    let (x, y) = match index {
        0 => (tile_width / 2, 0),
        1 => (tile_width / 4, tile_height / 2),
        2 => (0, tile_height / 4 * 3),
        3 => (0, tile_height / 2),
        4 => (tile_width / 4, tile_height / 4),
        5 => (tile_width / 4, 0),
        6 => (0, tile_height / 4),
        _ => (0, 0),
    };
    tail_offset_bits(x, y, 0)
}

/// Element position of a mip image inside the shared 64 KiB mip tail.
fn tail_offset_64k(index: u32, tile_width: u32, tile_height: u32) -> u32 {
    let (x, y) = match index {
        0 => (tile_width / 2, 0),
        1 => (0, tile_height / 2),
        2 => (tile_width / 4, 0),
        3 => (0, tile_height / 4),
        4 => (tile_width / 8, 0),
        5 => (tile_width / 16, tile_height / 8),
        6 => (0, tile_height / 16 * 3),
        7 => (0, tile_height / 8),
        8 => (tile_width / 16, tile_height / 16),
        _ => (0, 0),
    };
    tail_offset_bits(x, y, 0)
}

/// Block edge, storage element bytes and 4 KiB tile shape of a format. A
/// block-compressed element is one 4×4 block of eight or sixteen bytes.
fn format_class(format: u32) -> Option<(u32, u32, u32, u32)> {
    Some(match format {
        1..=4 => (1, 16, 16, 16), // RGBA32.
        9..=18 => (1, 8, 32, 16), // RGBA16 and RG32.
        // RG8, color R16 and the packed 16-bit BGR formats (B5G6R5, B5G5R5A1, B4G4R4A4): the layout goes by
        // element size alone.
        48..=54 | 56..=59 | 85 | 86 | 115 => (1, 2, 64, 32),
        60..=65 => (1, 1, 64, 64), // R8 and A8.
        // Packed RGB, RGBA8, RG16, R32 (color), and BGR(A/X)8.
        23..=39 | 41..=43 | 67 | 87 | 88 | 90..=93 => (1, 4, 32, 32),
        // BC1 and BC4 each store a 4x4 block in eight bytes.
        70..=72 | 79..=81 => (4, 8, 32, 16),
        // BC2/3/5/6H/7 each store a 4x4 block in 16 bytes.
        73..=78 | 82..=84 | 94..=99 => (4, 16, 16, 16),
        _ => return None,
    })
}

/// Unpadded size of mip 0 in bytes, with a block-compressed element counted as
/// one block. This is the per-slice surface size the swizzle-mode choice is
/// compared to.
#[must_use]
pub fn mip_zero_bytes(desc: &Desc) -> Option<u64> {
    let (block, element_bytes, ..) = format_class(desc.format)?;
    let block = u64::from(block);
    let width = desc.width.div_ceil(block);
    let height = u64::from(desc.height).div_ceil(block);
    Some(width.saturating_mul(height).saturating_mul(u64::from(element_bytes)))
}

/// Formats the 64 KiB color profiles place for a render or metadata flag: the
/// uncompressed color family the console accepts in those layouts.
pub(crate) fn color_64k_format(format: u32) -> bool {
    matches!(format, 1..=4 | 9..=18 | 23..=39 | 41..=43 | 48..=54 | 56..=65 | 85..=88 | 90..=93 | 115)
}

/// Formats a UAV-only resource may place in the 64 KiB profiles once it
/// outgrows one bank. The block-compressed formats share those profiles.
pub(crate) fn uav_64k_format(format: u32) -> bool {
    color_64k_format(format) || matches!(format, 70..=84 | 94..=99)
}

/// Whether a UAV-only descriptor takes the 64 KiB swizzle. It must need more
/// than one 64 KiB bank in mip 0; the render and metadata flag values force
/// the swizzle instead and are checked by the entry point.
#[must_use]
pub fn uav_64k(desc: &Desc) -> bool {
    desc.flags & 0x4 != 0 && desc.flags & 0x1 == 0 && uav_64k_format(desc.format) && mip_zero_bytes(desc).is_some_and(|bytes| bytes > 65536)
}

/// A texture description, as a title passes it to the layout functions.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Desc {
    /// Resource dimension: 1D, 2D or 3D.
    pub dimension: u32,
    /// Requested alignment in bytes; 0 for the default.
    pub alignment: u64,
    /// Width in texels.
    pub width: u64,
    /// Height in texels.
    pub height: u32,
    /// Array size, or depth for 3D.
    pub slices: u16,
    /// Mip level count.
    pub mips: u16,
    /// `DXGI_FORMAT` value.
    pub format: u32,
    /// Sample count.
    pub samples: u32,
    /// Sample quality.
    pub quality: u32,
    /// Tiling layout code.
    pub layout: u32,
    /// Resource flags.
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Mip {
    size: u64,
    offset: u64,
    slice_bytes: u64,
    pitch_texels: u32,
    pitch_bytes: u32,
    alignment: u32,
    pitch_elements: u32,
    padded_rows: u32,
    padded_depth: u32,
    width_elements: u32,
    height_elements: u32,
    width_texels: u32,
    height_texels: u32,
    depth: u32,
    slices: u32,
    swizzle: u32,
    reserved: [u32; 5],
    samples: u32,
    packed_tail: u32,
    padding: [u32; 2],
}

/// One plane's placement: its size, alignment and mip chain.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Plane {
    color_plane: u32,
    padding: u32,
    /// Plane size in bytes.
    pub size: u64,
    slice_bytes: u64,
    offset: u64,
    /// Plane alignment in bytes.
    pub alignment: u64,
    element_bytes: u32,
    unpacked_mips: u32,
    tail_mips: u32,
    reserved: u32,
    mips: [Mip; MAX_MIPS],
}

/// A whole resource's layout, laid out as the title's structure expects.
#[repr(C)]
pub struct Layout {
    /// Total size in bytes.
    pub bytes: u64,
    /// Required alignment in bytes.
    pub alignment: u64,
    /// Mip level count.
    pub mips: u32,
    /// Number of planes in use.
    pub plane_count: u32,
    /// Each plane's layout.
    pub planes: [Plane; 4],
    /// Resource dimension.
    pub dimension: u32,
    reserved: u32,
}

const _: () = {
    assert!(size_of::<Desc>() == 56 && core::mem::offset_of!(Desc, layout) == 44);
    assert!(size_of::<Mip>() == 0x70 && size_of::<Plane>() == 0x6c8);
    assert!(core::mem::offset_of!(Plane, mips) == 0x38);
    assert!(size_of::<Layout>() == 0x1b40 && core::mem::offset_of!(Layout, planes) == 0x18);
};

impl Layout {
    /// The layout of one plane as the title reads it: inactive planes and reserved fields zero.
    #[must_use]
    pub fn of_plane(plane: Plane, dimension: u32) -> Self {
        let plane = plane.into_abi();
        let mut planes = [Plane::default(); 4];
        planes[0] = plane;
        Self { bytes: plane.size, alignment: plane.alignment, mips: plane.mip_count(), plane_count: 1, planes, dimension, reserved: 0 }
    }

    /// Append the bounded color metadata plane used by the 64 KiB profile.
    ///
    /// # Panics
    ///
    /// Never: each `expect` converts a value the function has already bounded.
    pub fn append_color_metadata(&mut self, kind: u8) {
        let size = self.planes[0].color_metadata_size(kind);
        let (tile_width, tile_rows, block_bytes) = self.planes[0].metadata_block(kind);
        let alignment = if kind == 2 { 65536 } else { block_bytes };
        let slices = u64::from(self.planes[0].array_size());
        let per_slice = size / slices;
        let mut metadata = Plane {
            color_plane: if kind == 2 { 9 } else { 2 },
            size,
            slice_bytes: per_slice,
            offset: self.bytes,
            alignment,
            element_bytes: if kind == 2 { 1 } else { 0 },
            ..Plane::default()
        };
        // The depth-compression metadata reports its tile shape, swizzle and
        // per-slice mip size; the color-mask plane keeps the whole-plane mip
        // size and reports only the per-slice size on the plane.
        metadata.mips[0].size = if kind == 2 { per_slice } else { size };
        metadata.mips[0].alignment = u32::try_from(alignment).expect("64 KiB or a block's bytes");
        if kind == 2 {
            metadata.mips[0].pitch_elements = tile_width;
            metadata.mips[0].padded_rows = tile_rows;
            metadata.mips[0].padded_depth = 1;
            metadata.mips[0].slices = 1;
            metadata.mips[0].swizzle = 27;
            metadata.mips[0].samples = 1;
        }
        self.planes[1] = metadata;
        self.plane_count = 2;
        self.bytes += size;
    }
}

impl Plane {
    /// Bytes of color metadata of `kind` the base mip needs; 0 for none.
    #[must_use]
    pub fn color_metadata_size(&self, kind: u8) -> u64 {
        if kind == 0 {
            return 0;
        }
        let (tw, th, bytes) = self.metadata_block(kind);
        u64::from(self.mips[0].width_texels.div_ceil(tw))
            * u64::from(self.mips[0].height_texels.div_ceil(th))
            * bytes
            * u64::from(self.array_size())
    }

    /// Place a two-dimensional plane. Whether a row-major layout is allowed for
    /// a block-compressed format depends on the resource usage, which a
    /// `Desc` does not carry: the console rejects it for a default resource and
    /// places it for a staging one. The check belongs to the XG entry point.
    ///
    /// # Errors
    ///
    /// `E_NOTIMPL` for a layout this crate does not model, and `E_INVALIDARG` for a width, height or slice
    /// count out of range.
    pub fn compute(desc: &Desc) -> Result<Self, i32> {
        Self::place(desc)
    }

    /// Place a descriptor whose layout the caller has already validated.
    pub(crate) fn place(desc: &Desc) -> Result<Self, i32> {
        let Some((block, element_bytes, tile_width, tile_height)) = format_class(desc.format) else {
            return Err(E_NOTIMPL);
        };
        let linear = desc.layout == LINEAR;
        // A linear uncompressed render target with disabled color metadata
        // uses the same pitch, mip offsets and array stride as a shader resource.
        let placement_supported = if linear {
            let disabled_metadata_target = block == 1 && desc.flags & 0x0030_0000 != 0 && desc.flags & !0x0030_0005 == 0;
            (desc.flags & !0x0030_0004 == 0 || disabled_metadata_target) && matches!(desc.alignment, 0 | 256 | 4096 | 65536)
        } else {
            desc.layout == TILE_4K && desc.flags == 0 && matches!(desc.alignment, 0 | 4096)
        };
        if desc.dimension != 3 || desc.samples != 1 || desc.quality != 0 || !placement_supported {
            return Err(E_NOTIMPL);
        }
        if !(1..=16384).contains(&desc.width) || !(1..=16384).contains(&desc.height) || !(1..=2048).contains(&desc.slices) {
            return Err(E_INVALIDARG);
        }
        let width = u32::try_from(desc.width).expect("at most 16384 (checked above)");
        let levels = u32::from(desc.mips);
        if levels == 0 || levels > 1 + width.max(desc.height).ilog2() {
            return Err(E_INVALIDARG);
        }
        let mut plane =
            Self { color_plane: 1, element_bytes, unpacked_mips: levels, alignment: if linear { 256 } else { 4096 }, ..Self::default() };
        // Padded levels round the original extent up. Visible mip dimensions round down.
        for level in 0..levels {
            let scale = 1 << level;
            let w = width.div_ceil(block * scale);
            let h = desc.height.div_ceil(block * scale);
            if !linear && levels > 1 && w <= tile_width / 2 && h <= tile_height {
                plane.unpacked_mips = plane.unpacked_mips.min(level);
            }
            let in_tail = level >= plane.unpacked_mips;
            let tail_index = level.saturating_sub(plane.unpacked_mips);
            let (pitch, rows, alignment, swizzle) = if linear {
                (w.next_multiple_of(256 / element_bytes), h, 256, 0)
            } else if in_tail {
                // Small mips share one 4 KiB tile, down to a 256-byte microtile.
                let index = level - plane.unpacked_mips;
                ((tile_width >> (index + 1)).max(tile_width / 4), (tile_height >> index).max(tile_height / 4), 256, 1)
            } else {
                (w.next_multiple_of(tile_width), h.next_multiple_of(tile_height), 4096, 5)
            };
            let size = u64::from(pitch * element_bytes) * u64::from(rows);
            let width_texels = (width >> level).max(1);
            let height_texels = (desc.height >> level).max(1);
            plane.mips[level as usize] = Mip {
                size,
                slice_bytes: size,
                pitch_texels: pitch * block,
                pitch_bytes: pitch * element_bytes,
                alignment,
                pitch_elements: pitch,
                padded_rows: rows,
                padded_depth: u32::from(desc.slices),
                width_elements: width_texels.div_ceil(block),
                height_elements: height_texels.div_ceil(block),
                width_texels,
                height_texels,
                depth: u32::from(desc.slices),
                slices: 1,
                swizzle,
                samples: 1,
                packed_tail: u32::from(in_tail),
                padding: [if in_tail { tail_offset_4k(tail_index, tile_width, tile_height) } else { 0 }, 0],
                ..Mip::default()
            };
            if !in_tail {
                plane.size += size;
            }
        }
        plane.tail_mips = levels - plane.unpacked_mips;
        if plane.tail_mips > 0 {
            plane.size += 4096;
        }
        plane.slice_bytes = plane.size;
        // Smaller mips occupy the lower addresses in both layouts.
        let mut end = plane.size;
        for mip in &mut plane.mips[..levels as usize] {
            end -= mip.size;
            mip.offset = end;
        }
        plane.size *= u64::from(desc.slices);
        Ok(plane)
    }

    /// Mark a 4 KiB plane as the UAV X variant: every active level reports
    /// swizzle 21 and its tile index rotates the bank bits.
    pub fn select_uav_x(&mut self) {
        let levels = self.mip_count() as usize;
        for mip in &mut self.mips[..levels] {
            mip.swizzle = 21;
        }
    }

    /// Set the bank mask and bank stride for the version-4 Scarlett profile.
    /// The layout ABI exposes both fields and address queries use them to
    /// select the matching XOR equation. A 64 KiB mip tail stores its own
    /// marker (3) rather than the ABI's swizzle 27, and keeps the same banks.
    pub fn select_version_four(&mut self) {
        for mip in &mut self.mips {
            if matches!(mip.swizzle, 3 | 27) {
                mip.reserved[1] = 0xe000;
                mip.reserved[3] = 0x2000;
            }
        }
    }

    /// The plane as `XG_RESOURCE_LAYOUT` reports it. The mode stored for a
    /// microtiled mip tail marks our own decoding path and is not one of the
    /// ABI's swizzle modes, so every level is translated here.
    #[must_use]
    pub fn into_abi(mut self) -> Self {
        let alignment = self.alignment;
        for mip in &mut self.mips {
            mip.swizzle = abi_swizzle_mode(alignment, mip.swizzle);
        }
        self
    }

    /// Visible dimensions in storage elements (blocks for BC formats).
    #[must_use]
    pub fn mip_extent(&self, level: u32) -> Option<(u32, u32, u32, bool)> {
        let mip = self.mips.get(level as usize)?;
        (level < self.mip_count()).then_some((mip.width_elements, mip.height_elements, mip.depth, mip.swizzle == 0))
    }

    /// Logical texel dimensions and primary hardware image swizzle.
    #[must_use]
    pub fn image_extent(&self) -> (u32, u32, u32) {
        let mip = &self.mips[0];
        (mip.width_texels, mip.height_texels, abi_swizzle_mode(self.alignment, mip.swizzle))
    }

    /// Byte offset of mip `level` in the plane.
    #[must_use]
    pub fn mip_offset(&self, level: u32) -> Option<u64> {
        self.mips.get(level as usize).filter(|_| level < self.mip_count()).map(|m| m.offset)
    }

    /// Mips laid out on their own, before the packed tail.
    #[must_use]
    pub fn unpacked_mip_count(&self) -> u32 {
        self.unpacked_mips
    }

    /// Every mip, the packed tail included.
    #[must_use]
    pub fn mip_count(&self) -> u32 {
        self.unpacked_mips + self.tail_mips
    }

    /// Array size, or depth for 3D.
    #[must_use]
    pub fn array_size(&self) -> u32 {
        self.mips[0].depth
    }

    /// Bytes per element: a texel, or a 4×4 block for BC formats.
    #[must_use]
    pub fn element_bytes(&self) -> u32 {
        self.element_bytes
    }

    /// BC formats address 4×4 texel blocks. Other single-plane formats address texels.
    #[must_use]
    pub fn texels_per_element_axis(&self) -> u32 {
        self.mips[0].pitch_texels / self.mips[0].pitch_elements
    }

    /// Texels covered by one metadata tile, `(width, height)`.
    #[must_use]
    pub fn metadata_tile_shape(&self) -> (u32, u32) {
        match self.element_bytes {
            16 => (512, 256),
            8 => (512, 512),
            4 => (1024, 512),
            2 => (1024, 1024),
            _ => (2048, 1024),
        }
    }

    /// Metadata tiles across the base mip.
    #[must_use]
    pub fn metadata_tile_stride(&self) -> u32 {
        self.mips[0].width_texels.div_ceil(self.metadata_tile_shape().0)
    }

    /// Metadata tile rows down the base mip.
    #[must_use]
    pub fn metadata_tile_rows(&self) -> u32 {
        self.mips[0].height_texels.div_ceil(self.metadata_tile_shape().1)
    }

    /// Range within the Xbox allocation occupied by this mip, including padding.
    #[must_use]
    pub fn mip_range_in_slice(&self, slice: u32, level: u32) -> Option<core::ops::Range<u64>> {
        if slice >= self.array_size() || level >= self.mip_count() {
            return None;
        }
        let mip = &self.mips[level as usize];
        let base = u64::from(slice) * self.slice_bytes;
        Some(base + mip.offset..base + mip.offset + mip.size)
    }

    /// Byte offset of element `(x, y)` of mip `level` in slice 0.
    #[must_use]
    pub fn element_offset(&self, level: u32, x: u64, y: u32) -> Option<u64> {
        self.element_offset_in_slice(0, level, x, y)
    }

    /// Byte offset of element `(x, y)` of mip `level` in `slice`.
    #[must_use]
    pub fn element_offset_in_slice(&self, slice: u32, level: u32, x: u64, y: u32) -> Option<u64> {
        self.element_offset_for_hardware(slice, level, x, y, false)
    }
}

type VolumeTile = (u32, u32, u32, &'static [u8], &'static [u8], &'static [u8]);

fn volume_tile(bytes: u32) -> Option<VolumeTile> {
    Some(match bytes {
        1 => (16, 16, 16, &[0, 1, 6, 9], &[3, 5, 8, 11], &[2, 4, 7, 10]),
        2 => (8, 16, 16, &[1, 6, 9], &[3, 5, 8, 11], &[2, 4, 7, 10]),
        4 => (8, 16, 8, &[2, 6, 9], &[3, 5, 8, 11], &[4, 7, 10]),
        8 => (8, 8, 8, &[3, 6, 9], &[5, 8, 11], &[4, 7, 10]),
        16 => (4, 8, 8, &[6, 9], &[5, 8, 11], &[4, 7, 10]),
        _ => return None,
    })
}

fn microtile_bits(bytes: u32, mode: u32) -> Option<(&'static [u8], &'static [u8])> {
    Some(match (bytes, mode) {
        (1, 1) => (&[0, 1, 2, 3], &[4, 5, 6, 7]),
        (1, 2) => (&[0, 1, 2, 6], &[4, 3, 5, 7]),
        (2, 1 | 2) => (&[1, 2, 3, 7], &[4, 5, 6]),
        (4, 1) => (&[2, 3, 7], &[4, 5, 6]),
        (4, 2) => (&[2, 3, 6], &[4, 5, 7]),
        (8, 1) => (&[3, 6, 7], &[4, 5]),
        (8, 2) => (&[3, 5, 6], &[4, 7]),
        (16, 1) => (&[6, 7], &[4, 5]),
        (16, 2) => (&[4, 6], &[5, 7]),
        _ => return None,
    })
}

fn scatter(value: u32, positions: &[u8]) -> u32 {
    positions.iter().enumerate().fold(0, |bits, (i, bit)| bits | (((value >> i) & 1) << bit))
}
