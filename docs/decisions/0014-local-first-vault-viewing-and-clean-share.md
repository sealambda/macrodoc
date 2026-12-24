# Local-First Vault Gallery, RAM-First Viewing, and Clean Share

- **Status:** accepted
- **Date:** 2026-12-16
- **Scope:** `crates/macrodoc-vault`, `crates/macrodoc-engine`, `crates/macrodoc-ffi`, `apps/ios`, `apps/android`

## Context and Problem Statement

Earlier builds forced every saved scan onto a placeholder sync outbox target and offered only a text-search list in the vault UI. They also exported decrypted PDFs to unhardened temp paths through a UniFFI file-path helper and lacked privacy scrubbing at OS share time. Users need a complete local-first document vault with zero-flash viewing, metadata curation, and default-ON share scrubbing.

## Decision Drivers

- Make `Macrodoc` useful with zero third-party sync server configured, while keeping later opt-in sync to Paperless-ngx or Git `inbox/`.
- Keep decrypted PDFs off flash during normal viewing and drop viewer and preview buffers synchronously on `0s` vault lock.
- Strip identifying metadata and `/AF` `macrodoc.json` by default when sharing scans, without re-encoding `JBIG2` or `JPEG` streams or breaking third-party signed PDFs.
- Preserve zero `Photos.framework` linkage on iOS and stay strictly under the `<= 418 MiB` active RSS ceiling.

## Considered Options

- **Option 1 (Hybrid Viewing and Sharing):**
  - Make `save_batch` local-first (`sync_target: None` default) on consolidated vault schema `v3` with frozen `sync_filename_stem` so later local edits never duplicate remote uploads. Enable `PRAGMA secure_delete = ON` and run `FTS5` `'optimize'` on delete. Run `PRAGMA wal_checkpoint(TRUNCATE)` on delete and vault lock.
  - Export paginated `<= 64 KiB` UniFFI metadata APIs (`query_documents`, `get_document_detail`, `update_document_metadata`, `review_extracted_field`, `delete_document`) alongside data-plane C ABI and direct Rust Android JNI (`macrodoc_vault_*`, `openVaultPdfMemfd`, `streamVaultPdfToFd`).
  - View PDFs RAM-first: Rust lends the decrypted bytes to a callback and wipes them before the call returns. The iOS callback copies `<= 16 MiB` PDFs into RAM `Data`, so `PDFKit` background threads never read Rust memory. Larger PDFs use an `NSFileProtectionComplete` file in `vault/view_tmp/`. Android opens a sealed anonymous `memfd` (`F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL`) for `PdfRenderer`.
  - Default OS sharing (`scrub_mode = 1`) for scans (`origin = scan | import_image`) to a lossless `hayro-syntax -> pdf-writer` `PDF/A-3u -> PDF/A-2u` rewrite with zero image re-encoding, minimal XMP, no trailer `/Info`, and ULID-free filenames. Write share copies to hardened `clean_share/` directories (iOS `NSFileProtectionComplete`; Android `FileProvider` plus direct-FD SAF) swept on lock and startup. iOS also sweeps on dismiss. Android does not, because the receiving app might still read the file. Share third-party imported PDFs verbatim with an explicit UI badge, and reject `/Encrypt` PDFs (including empty user passwords) at import.
  - Import images strictly through OS document pickers (`fileImporter`, `OpenDocument`) and Share Extensions (`MDOCIMG1` EXIF-stripped RGB8 sealed with `HPKE`), keeping zero `Photos.framework` linkage.
- **Option 2:** Stream shares through non-seekable pipes or `DataRepresentation` (breaks Android `ContentProvider` seeking and spikes iOS heap on large PDFs).
- **Option 3:** Run the scrubber blindly over third-party imported PDFs (risks leaving EXIF inside embedded `JPEG` images, deleting form widgets, or breaking `PAdES` signatures).

## Decision Outcome

Chosen option: **Option 1**, because separating RAM-first viewing from hardened ephemeral clean-share files prevents OS share-sheet seeking failures and heap spikes. It keeps plaintext off flash during viewing, preserves bit-exact images on clean share, and handles external PDFs safely.

### Consequences

- Good, because `verapdf --flavour 2u` validates scrubbed scans with zero errors, identical raw image stream SHA-256 hashes, pixel-exact `hayro` rendering, and zero leaked metadata tokens (`macrodoc.json`, `Macrodoc`, `CreateDate`, `Producer`, trailer `/Info`).
- Good, because pausing `AVCaptureSession` and `CMMotionManager` whenever Vault, Viewer, Batch Review, or Settings overlays open stops background 60 fps `DocSeg` and 200 Hz IMU drain.
- Good, because `MacrodocShareExt` stays pure Swift (`<= 28 MiB` budget) with zero `libmacrodoc_ffi.a` or `Photos.framework` linkage.
- Bad, because third-party imported PDFs keep their original metadata when re-shared; the UI flags them explicitly as unmodified originals.

### Verification Seam

- `macrodoc-engine` `pdf_scrub` tests (`verapdf --flavour 2u`, image-stream SHA-256 parity, pixel parity, leak scan, idempotency) and `pdf_import_security` (`/Encrypt` empty-user-password rejection).
- `macrodoc-ffi` `vault_data_plane_tests` (local-only `save_batch`, frozen `sync_filename_stem`, clean-share `3u -> 2u` vs original, synchronous lock wipe, secure delete).
- `./scripts/m-ios.sh` (zero `Photos.framework` and zero `libmacrodoc_ffi.a` in ShareExt) and `./scripts/m-android.sh --skip-diffoscope` (19 verified JNI exports, `0x4000` ELF alignment, `detekt`, `lintRelease`, unit tests).
