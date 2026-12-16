# Physical Hardware Benchmarks

This record preserves dated empirical measurements collected on physical Apple hardware (`2026-12-15`) that ground `Macrodoc` single-CPU-kernel, band-streaming, and `sRGB-v4.icc` architectural decisions.

## 1. Test Environment

- **Host workstation:** `Apple M5 Pro`, `macOS`, `Xcode 27.2` (`27B52`), `rustc 1.100.1`, `verapdf 1.30.2`, `Apple container 1.5.0`.
- **Physical handset:** `iPhone 16 Pro Max` (`iPhone17,2`, `A18 Pro`, `iOS 27.2.1`).
- **Build target:** `Macrodoc-Sideload` (`1-App-ID`, `MacrodocSideloadTests`), `Release` Rust `libmacrodoc_ffi.a`.

## 2. `A18 Pro` CPU versus Removed `MacrodocMetal` Measurement

Before deleting `MacrodocMetal` (see [ADR-0005](../decisions/0005-single-cpu-tile-kernel-and-deferred-gpu.md)), `MemoryMetricsTests` executed 1 warmup + 3 timed runs per backend over identical `NV12` `IOSurface` frames:

| Resolution & Build | CPU Mean (`ms`) | Metal Mean (`ms`) | End-to-End Speedup | CPU PDF (`B`) | Metal PDF (`B`) |
| :--- | ---: | ---: | ---: | ---: | ---: |
| `2048×2560` (6 tiles, `Debug` Swift `-Onone`) | `1,130.07` | `1,156.83` | `0.98×` | `58,925` | `59,242` |
| `2048×2560` (6 tiles, `Release` Swift `-O`) | `1,081.27` | `934.51` | `1.16×` | `58,949` | `59,266` |
| `4096×5120` (20 tiles, `Release` Swift `-O`) | `5,178.61` | `4,372.35` | `1.18×` | — | — |
| Post-removal single CPU path (`2048×2560`, `Debug` Swift) | `1,048.16` | — | — | `58,949` | — |

Per-stage `4096×5120` profiling showed Metal's 20-tile stage ran `5.18×` faster (`250.66 ms` versus `1,298.45 ms`). However, non-tile CPU stages consumed `76.3%` (`~4.1 s`: `2,437.8 ms` `rxing` scanning, `850.6 ms` 400-DPI harmonic fill, and `798.7 ms` double-spool crypto). Removing `MacrodocMetal` cut `2,457` net lines and immediately lowered `320×440` `XCTMemoryMetric` average peak RAM from `55.4 MiB` (`56,752.8 kB`) to `51.5 MiB` (`52,709.2 kB`), unlocking the CPU/band optimizations below.

## 3. `4096×5120` End-to-End Optimization Progression (`iPhone 16 Pro Max`, `Release`)

| Baseline / Wave (Commit) | Key Changes | `4096×5120` Mean (`ms`) | `4096×5120` `XCTMemoryMetric` Avg / Steady (`MiB`) | `libmacrodoc_ffi.a` (`MiB`) | `MacrodocShareExt` Mach-O |
| :--- | :--- | ---: | ---: | ---: | ---: |
| Pre-optimization baseline (`3e078036`) | Single CPU tile kernel, `sRGB-v4.icc`, `BGTaskScheduler` fix | `5,354.80` | `175.8` / `188.8` max | `197.5` | `2.93 MiB` (linked `.a`) |
| Safety & dependency purge (`d3e5bcbe` -> `1b42a8cc`) | `panic = "unwind"`, `NSFileProtectionComplete`, `rxing` minimal features, `png 0.18.1`, low-res harmonic fill, constant-RAM `MDOCBAK1`, `Tz` text width | — | — | `149.0` | `2.93 MiB` |
| Bounded scan & pure-Swift ShareExt (`0fedc1d8`) | `VNDetectBarcodesRequest` ROI handoff, pure-Swift `CryptoKit.HPKE` ShareExt, `ort::ep::XNNPACK`, real Mach `task_vm_info` governor | `2,024.21` (`2.65×`) | `<= 418` PASS | `149.0` | `132.8 KiB` (`-95.6%`) |
| Direct `NV12` band streaming (`5fb0015e`) | Direct `NV12` residency, single-pass `256`-row bands (zero tile crypto), persistent pool, SIMD `Lanczos` LUT, `256×256` chunks, parallel `MRC`, `hayro-jbig2` verification | `855.25` (`6.26×`; warm `819.74`) | `216.5` / `200.8` (`0` priority inversions) | `149.0` | `132.8 KiB` |
| Mobile `hayro` split & unified `aws-lc-rs` (`79f13744`) | Exclude `hayro` page renderer on mobile, unify `AES-256-GCM` on `aws-lc-rs`, thin `macrodoc-ffi`, native Android 17 `BiometricPrompt` + `ActivityResultContracts` | `917.40` (`5.84×`; warm `879.14`, thermal steady-state; `271,383 B` PDF) | `226.2` / `207.7` (`-15.3 MiB` delta, `0` leaks) | `109.5` (`-44.6%`) | `132.8 KiB` |

## 4. Physical Device Integration Test Results (`iPhone 16 Pro Max`, `iOS 27.2.1`)

| Test Case | Measured Result | Gate / Requirement | Status |
| :--- | :--- | :--- | :---: |
| `MemoryMetricsTests` (`4096×5120`, `Release`) | `917.40 ms` mean (`879.14 ms` warm), `226.2 MiB` avg / `207.7 MiB` steady | `<= 418 MiB` (`0` priority inversions) | PASS |
| `testBundledSqlcipherRejectsWrongKey` | `0.007 s` | Wrong key rejected (`hmac` fail) | PASS |
| `testKeystoreStagedIngressRootAndDrain` | `0.051 s` | `HPKE` seal + `hayro` drain `== 1` | PASS |
| `testPdfKitRendersExportedSeg39Jbig2NonInverted` | `0.084 s` (`Release`), `0` `ColorSync` warnings | Non-inverted `Seg 39` + `sRGB-v4.icc` | PASS |
| `testVaultPdfExportAndBackupStreaming` | `0.183 s` | Atomic `save_batch` + `MDOCSTR2` | PASS |

## 5. Open Pre-`1.0` Hardware Checkpoints

- Physical `Google Pixel` (`Android 17 / API 37`) `m-hw-android` profiling (`Perfetto`, `meminfo`, `StrongBox` lock-wipe).
- Physical 24-sheet (`C1–C8`) multi-app copy-stand benchmark (`m-bench score` + double-blind Bradley-Terry panel).
- Physical `Macrodoc-Full` (`MacrodocShareExt.appex`) `xctrace` profiling under a paid Apple Developer account.
