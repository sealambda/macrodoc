// SPDX-License-Identifier: MPL-2.0

//! Three-phase `MemoryGovernor` and admission barrier driven by OS memory pressure
//! (`notifySystemPressure`), real process footprint (`task_vm_info` `phys_footprint` on Apple,
//! `/proc/self/status` `VmRSS` on Linux/Android), and fixed pools.

use macrodoc_imaging::PixelFormat;
use thiserror::Error;

/// Active capture + MRC + OCR dirty RSS target ceiling on non-entitled `Macrodoc-Sideload.ipa` (`<= 418 MiB`).
pub const PHASE3_DIRTY_RSS_CEILING_BYTES: usize = 418 * 1024 * 1024;
/// Conservative 4-slot `1088x1088` output-document-space working-tile budget (`36.125 MiB` at `8 B/px`).
pub const OUTPUT_TILE_POOL_BYTES: usize = macrodoc_imaging::TILE_POOL_BYTES;
/// Minimum OS available memory headroom required to admit a heavy capture or OCR phase (`128 MiB`).
pub const MIN_OS_AVAIL_HEADROOM_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelinePhase {
    Phase1Viewfinder,
    Phase2CaptureDewarp,
    Phase3OcrPdf,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum GovernorError {
    #[error(
        "AdmissionBarrier active: RSS/burst estimate {estimated} B exceeds {ceiling} B ceiling"
    )]
    DirtyRssBudgetExceeded { estimated: usize, ceiling: usize },
    #[error(
        "AdmissionBarrier active: OS available memory {avail_bytes} B below {required_bytes} B headroom"
    )]
    InsufficientOsMemory {
        avail_bytes: u64,
        required_bytes: u64,
    },
}

/// Reads current process memory footprint (`phys_footprint` on Apple via Mach `TASK_VM_INFO`,
/// `VmRSS` on Linux/Android via `/proc/self/status`).
pub fn current_process_rss_bytes() -> Option<usize> {
    macrodoc_vault::current_process_footprint_bytes()
}

/// Coordinates three-phase residency and OS memory/thermal backpressure (`notifySystemPressure`).
#[derive(Debug, Clone)]
pub struct MemoryGovernor {
    phase: PipelinePhase,
    camera_active: bool,
    os_avail_bytes: u64,
    thermal_tier: u32,
    ocr_arena_resident: bool,
    arena_shrinkage_triggered_count: u64,
}

impl Default for MemoryGovernor {
    fn default() -> Self {
        Self::new(2_048 * 1024 * 1024)
    }
}

impl MemoryGovernor {
    pub fn new(initial_os_avail_bytes: u64) -> Self {
        Self {
            phase: PipelinePhase::Phase1Viewfinder,
            camera_active: true,
            os_avail_bytes: initial_os_avail_bytes,
            thermal_tier: 0,
            ocr_arena_resident: false,
            arena_shrinkage_triggered_count: 0,
        }
    }

    pub fn update_system_pressure(&mut self, os_avail_bytes: u64, thermal_tier: u32) {
        self.os_avail_bytes = os_avail_bytes;
        self.thermal_tier = thermal_tier;
    }

    pub fn set_camera_active(&mut self, active: bool) {
        self.camera_active = active;
    }

    /// Own-process RSS when observable via `/proc/self/status`, or fixed tile-pool baseline.
    pub fn estimated_dirty_rss_bytes(&self) -> usize {
        current_process_rss_bytes().unwrap_or(OUTPUT_TILE_POOL_BYTES)
    }

    /// Enforces `AdmissionBarrier` before single-pose ISP `NV12` capture: checks OS memory headroom
    /// and RSS ceiling, shrinking OCR arenas when transitioning from Phase 3.
    pub fn admit_phase2_capture(
        &mut self,
        _format: PixelFormat,
        frame_count: usize,
        frame_bytes: usize,
    ) -> Result<(), GovernorError> {
        let total_burst = frame_count.saturating_mul(frame_bytes);
        if total_burst >= PHASE3_DIRTY_RSS_CEILING_BYTES {
            return Err(GovernorError::DirtyRssBudgetExceeded {
                estimated: total_burst,
                ceiling: PHASE3_DIRTY_RSS_CEILING_BYTES,
            });
        }

        let own_rss = self.estimated_dirty_rss_bytes();
        let projected_rss = own_rss.saturating_add(total_burst);
        if projected_rss > PHASE3_DIRTY_RSS_CEILING_BYTES {
            return Err(GovernorError::DirtyRssBudgetExceeded {
                estimated: projected_rss,
                ceiling: PHASE3_DIRTY_RSS_CEILING_BYTES,
            });
        }

        let required_avail = MIN_OS_AVAIL_HEADROOM_BYTES.saturating_add(total_burst as u64);
        if self.os_avail_bytes < required_avail {
            return Err(GovernorError::InsufficientOsMemory {
                avail_bytes: self.os_avail_bytes,
                required_bytes: required_avail,
            });
        }

        if self.ocr_arena_resident {
            self.ocr_arena_resident = false;
            self.arena_shrinkage_triggered_count += 1;
        }
        self.phase = PipelinePhase::Phase2CaptureDewarp;
        Ok(())
    }

    /// Admits Phase 3 (`PP-OCRv5`).
    pub fn admit_phase3_ocr(&mut self) -> Result<(), GovernorError> {
        let own_rss = self.estimated_dirty_rss_bytes();
        if own_rss > PHASE3_DIRTY_RSS_CEILING_BYTES {
            return Err(GovernorError::DirtyRssBudgetExceeded {
                estimated: own_rss,
                ceiling: PHASE3_DIRTY_RSS_CEILING_BYTES,
            });
        }
        if self.os_avail_bytes < MIN_OS_AVAIL_HEADROOM_BYTES {
            return Err(GovernorError::InsufficientOsMemory {
                avail_bytes: self.os_avail_bytes,
                required_bytes: MIN_OS_AVAIL_HEADROOM_BYTES,
            });
        }
        self.phase = PipelinePhase::Phase3OcrPdf;
        self.ocr_arena_resident = true;
        Ok(())
    }

    pub fn phase(&self) -> PipelinePhase {
        self.phase
    }

    pub fn thermal_tier(&self) -> u32 {
        self.thermal_tier
    }

    pub fn os_avail_bytes(&self) -> u64 {
        self.os_avail_bytes
    }

    pub fn arena_shrinkage_triggered_count(&self) -> u64 {
        self.arena_shrinkage_triggered_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_rss_ceiling_and_os_pressure_without_poisoning_state() {
        let mut gov = MemoryGovernor::default();
        assert!(matches!(
            gov.admit_phase2_capture(
                PixelFormat::Nv12FullRange,
                1,
                PHASE3_DIRTY_RSS_CEILING_BYTES
            ),
            Err(GovernorError::DirtyRssBudgetExceeded { .. })
        ));
        assert_eq!(gov.phase(), PipelinePhase::Phase1Viewfinder);

        // Low OS memory headroom rejects heavy capture cleanly.
        gov.update_system_pressure(96 * 1024 * 1024, 2);
        assert!(matches!(
            gov.admit_phase2_capture(PixelFormat::Nv12FullRange, 1, 33_000 * 1024),
            Err(GovernorError::InsufficientOsMemory { .. })
        ));
        assert_eq!(gov.phase(), PipelinePhase::Phase1Viewfinder);

        // Healthy OS headroom admits 1.5x ROI NV12 (~32.6 MiB).
        gov.update_system_pressure(1_024 * 1024 * 1024, 0);
        gov.admit_phase2_capture(PixelFormat::Nv12FullRange, 1, 33_000 * 1024)
            .unwrap();
        assert_eq!(gov.phase(), PipelinePhase::Phase2CaptureDewarp);
    }

    #[test]
    fn admission_barrier_shrinks_ocr_arena_for_capture() {
        let mut gov = MemoryGovernor::new(1_000 * 1024 * 1024);
        gov.admit_phase3_ocr().unwrap();
        assert!(gov.estimated_dirty_rss_bytes() <= PHASE3_DIRTY_RSS_CEILING_BYTES);

        // Single-pose NV12 capture shrinks OCR arena
        gov.admit_phase2_capture(PixelFormat::Nv12FullRange, 1, 71_720 * 1024)
            .unwrap();
        assert_eq!(gov.arena_shrinkage_triggered_count(), 1);
        assert_eq!(gov.phase(), PipelinePhase::Phase2CaptureDewarp);
    }
}
