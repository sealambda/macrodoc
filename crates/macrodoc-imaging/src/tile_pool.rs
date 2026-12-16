// SPDX-License-Identifier: MPL-2.0

//! Fixed 4-slot `1088x1088` output-document-space tile pool scheduler (`36.125 MiB`).

use crate::{MAX_ACTIVE_TILE_SLOTS, TILE_HALO_PX, TILE_SLOT_PX, TILE_VALID_PX, TileRect};

/// Conservative byte budget of the 4-slot `1088x1088` output-document-space working-tile pool (`36.125 MiB` at `8 B/px`).
pub const TILE_POOL_BYTES: usize =
    MAX_ACTIVE_TILE_SLOTS * (TILE_SLOT_PX as usize) * (TILE_SLOT_PX as usize) * 8;

/// Zero-based pool slot identifier `[0..4)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolSlotId(pub u8);

/// Opaque zero-copy hardware frame handle (`IOSurfaceRef` on iOS / `AHardwareBuffer*` on Android).
#[derive(Debug, Clone, Copy)]
pub struct ExternalFrameHandle {
    pub raw_ptr: usize,
    pub width: u32,
    pub height: u32,
}

/// Fixed 4-slot `1088x1088` output-document-space pool scheduler (`36.125 MiB` total).
#[derive(Debug)]
pub struct OutputTilePoolScheduler {
    next_slot: usize,
}

impl Default for OutputTilePoolScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputTilePoolScheduler {
    pub fn new() -> Self {
        Self { next_slot: 0 }
    }

    pub fn acquire_slot(&mut self) -> PoolSlotId {
        let slot = PoolSlotId((self.next_slot % MAX_ACTIVE_TILE_SLOTS) as u8);
        self.next_slot = self.next_slot.wrapping_add(1);
        slot
    }

    pub fn compute_page_tiles(doc_w: u32, doc_h: u32) -> Vec<TileRect> {
        let tx = doc_w.div_ceil(TILE_VALID_PX);
        let ty = doc_h.div_ceil(TILE_VALID_PX);
        let mut tiles = Vec::with_capacity((tx * ty) as usize);
        for row in 0..ty {
            let y = row * TILE_VALID_PX;
            let height = TILE_VALID_PX.min(doc_h - y);
            for col in 0..tx {
                let x = col * TILE_VALID_PX;
                let width = TILE_VALID_PX.min(doc_w - x);
                tiles.push(TileRect {
                    x,
                    y,
                    width,
                    height,
                    halo_px: TILE_HALO_PX,
                });
            }
        }
        tiles
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_pool_matches_fixed_36_125_mib_budget() {
        assert_eq!(TILE_POOL_BYTES, 37_879_808);
        let tiles = OutputTilePoolScheduler::compute_page_tiles(4096, 5120);
        assert_eq!(tiles.len(), 20);
    }
}
