// Part of XSEmu, GPL-3.0-or-later.
//! Where a reserved texture's tiles sit in its console layout: the 64 KiB page of title memory each D3D12 tile
//! coordinate names, for the queue's tile mappings. Only a single-sampled 2D colour texture (or array) whose layout
//! keeps its images in 64 KiB blocks has tiles that are whole pages: one block holds exactly one standard tile
//! (256×256 elements at one byte, 256×128 at two, 128×128 at four, 128×64 at eight, 64×64 at sixteen, as D3D12's
//! standard tile shapes), so a tile is the page that holds its first element. The mips laid out in the block of the
//! mip tail are a slice's packed mips: one tile, the page that holds the first of them.

use super::Surface;

/// Bytes of one tile.
pub const TILE: u64 = 0x1_0000;

/// A reserved texture's tiles: per subresource, how many there are and where each sits.
pub struct Tiling {
    surface: Surface,
    /// Elements of one standard tile, `(width, height)`.
    shape: (u32, u32),
    /// Mips with standard tiles, before the packed ones.
    standard: u32,
    mips: u32,
    slices: u32,
    /// Each subresource's first tile in the whole resource's tile order, and the order's length last.
    starts: Vec<u64>,
}

/// A tile in D3D12's terms: `(x, y)` tiles into subresource `subresource`, or packed tile `x` of a slice through
/// any of its packed mips. The grid and the packed tile are the console's `GetResourceTiling`'s (`xg::tiling`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileAt {
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub subresource: u32,
}

impl Tiling {
    /// The tiling of `surface`, or why it has none the Core can map page by page.
    ///
    /// # Errors
    ///
    /// The reason, for a texture that isn't 2D, is a depth target, is multisampled or isn't in 64 KiB blocks.
    pub fn new(surface: Surface) -> Result<Self, String> {
        if surface.dimension() != 3 {
            return Err(format!("dimension {}: only 2D textures have page tiles here", surface.dimension()));
        }
        if surface.depth_stencil().is_some() {
            return Err("a depth target: its planes and HTILE are tiled apart".into());
        }
        let plane = surface.plane();
        if plane.color_samples() != 1 {
            return Err(format!("{} samples: only single-sampled textures have page tiles here", plane.color_samples()));
        }
        let (_, _, swizzle) = plane.image_extent();
        // The 64 KiB modes the console's own `GetResourceTiling` gives a tiling for (`xg::tiling`).
        if !matches!(swizzle, 10 | 17 | 18 | 24 | 27) || plane.alignment != TILE {
            return Err(format!("swizzle mode {swizzle}, alignment {:#x}: not in 64 KiB blocks", plane.alignment));
        }
        let shape = match plane.element_bytes() {
            1 => (256, 256),
            2 => (256, 128),
            4 => (128, 128),
            8 => (128, 64),
            16 => (64, 64),
            n => return Err(format!("{n} bytes an element: no standard tile shape")),
        };
        let (standard, mips, slices) = (plane.unpacked_mip_count(), plane.mip_count(), plane.array_size());
        let mut tiling = Tiling { surface, shape, standard, mips, slices, starts: Vec::new() };
        let mut at = 0u64;
        for sub in 0..mips * slices {
            tiling.starts.push(at);
            at += tiling.tiles_in(sub);
        }
        tiling.starts.push(at);
        Ok(tiling)
    }

    /// Tiles of the whole resource.
    #[must_use]
    pub fn tiles(&self) -> u64 {
        *self.starts.last().unwrap_or(&0)
    }

    /// Mips with standard tiles in each slice; the rest are packed.
    #[must_use]
    pub fn standard_mips(&self) -> u32 {
        self.standard
    }

    /// Tiles of one standard tile, in elements.
    #[must_use]
    pub fn shape(&self) -> (u32, u32) {
        self.shape
    }

    /// Subresource `sub`'s tiles across and down; a slice's packed tiles are `(packed, 1)` of its first packed mip
    /// and none of its others.
    #[must_use]
    pub fn extent(&self, sub: u32) -> (u32, u32) {
        let mip = sub % self.mips;
        if mip < self.standard {
            self.surface.plane().standard_tile_grid(mip, self.shape.0, self.shape.1).unwrap_or((0, 0))
        } else if mip == self.standard {
            (1, 1)
        } else {
            (0, 0)
        }
    }

    fn tiles_in(&self, sub: u32) -> u64 {
        let (w, h) = self.extent(sub);
        u64::from(w) * u64::from(h)
    }

    /// Where `at` falls in the resource's tile order: subresource by subresource, each row by row; none outside it.
    #[must_use]
    pub fn index(&self, at: TileAt) -> Option<u64> {
        if at.subresource >= self.mips * self.slices || at.z != 0 {
            return None;
        }
        let (mip, slice) = (at.subresource % self.mips, at.subresource / self.mips);
        let sub = if mip > self.standard { slice * self.mips + self.standard } else { at.subresource };
        let (w, h) = self.extent(sub);
        (at.x < w && at.y < h).then(|| self.starts[sub as usize] + u64::from(at.y) * u64::from(w) + u64::from(at.x))
    }

    /// The tile at `index` in the resource's tile order.
    #[must_use]
    pub fn at(&self, index: u64) -> Option<TileAt> {
        if index >= self.tiles() {
            return None;
        }
        let sub = self.starts.partition_point(|&s| s <= index) - 1;
        let (w, _) = self.extent(sub as u32);
        let k = (index - self.starts[sub]) as u32;
        Some(TileAt { x: k % w, y: k / w, z: 0, subresource: sub as u32 })
    }

    /// The byte offset from the texture's start of the page that tile `index` of the resource's tile order is.
    #[must_use]
    pub fn page(&self, index: u64) -> Option<u64> {
        let at = self.at(index)?;
        let (mip, slice) = (at.subresource % self.mips, at.subresource / self.mips);
        let (x, y) = if mip < self.standard { (at.x * self.shape.0, at.y * self.shape.1) } else { (0, 0) };
        let element = self.surface.element_offset(0, mip, u64::from(x), y, slice, 0)?;
        Some(element.offset / TILE * TILE + if mip < self.standard { 0 } else { u64::from(at.x) * TILE })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Desc, Hardware};
    use super::*;

    /// A 2D R8G8B8A8 texture in the console's 64 KiB display swizzle, the layout titles reserve.
    fn sparse(width: u64, height: u32, slices: u16, mips: u16) -> Tiling {
        let desc =
            Desc { dimension: 3, alignment: 0, width, height, slices, mips, format: 28, samples: 1, quality: 0, layout: 266, flags: 0 };
        Tiling::new(Surface::from_desc(&desc, Hardware::Lockhart).unwrap()).unwrap()
    }

    #[test]
    fn each_standard_tile_is_the_one_page_all_its_elements_are_in() {
        let t = sparse(512, 384, 2, 1);
        assert_eq!((t.extent(0), t.extent(1), t.tiles()), ((4, 3), (4, 3), 24));
        let mut pages = std::collections::BTreeSet::new();
        for i in 0..t.tiles() {
            let at = t.at(i).unwrap();
            assert_eq!(t.index(at), Some(i));
            let page = t.page(i).unwrap();
            assert!(pages.insert(page), "tile {i} shares page {page:#x}");
            for (dx, dy) in [(0, 0), (127, 0), (0, 127), (127, 127), (64, 33)] {
                let e = t.surface.element_offset(0, 0, u64::from(at.x * 128 + dx), at.y * 128 + dy, at.subresource, 0).unwrap();
                assert_eq!(e.offset / TILE * TILE, page, "element ({dx}, {dy}) of tile {at:?}");
            }
        }
        assert!(pages.iter().all(|&p| p < t.surface.size()));
    }

    #[test]
    fn packed_mips_are_one_tile_a_slice_through_any_of_them() {
        let t = sparse(1024, 1024, 2, 11);
        let standard = t.standard_mips();
        assert!(standard > 0 && standard < 11, "{standard} standard mips");
        let first = TileAt { x: 0, y: 0, z: 0, subresource: 11 + standard };
        let later = TileAt { subresource: 11 + 10, ..first };
        let packed = t.index(first).unwrap();
        assert_eq!(t.index(later), Some(packed));
        assert_eq!(t.index(TileAt { x: 1, ..first }), None);
        assert_eq!(t.tiles(), 2 * (t.starts[11] - t.starts[0]));
        let tail = t.surface.mip_offset(0, standard).unwrap();
        let page = t.page(packed).unwrap();
        assert!(page / TILE * TILE == page && page <= t.surface.element_offset(0, standard, 0, 0, 1, 0).unwrap().offset);
        assert_ne!(page, t.page(t.index(TileAt { subresource: standard, ..first }).unwrap()).unwrap());
        assert!(tail < t.surface.size());
    }

    #[test]
    fn a_texture_in_4k_blocks_has_no_page_tiles() {
        let desc = Desc {
            dimension: 3,
            alignment: 0,
            width: 256,
            height: 256,
            slices: 1,
            mips: 1,
            format: 28,
            samples: 1,
            quality: 0,
            layout: 261,
            flags: 0,
        };
        assert!(Tiling::new(Surface::from_desc(&desc, Hardware::Lockhart).unwrap()).is_err());
    }
}
