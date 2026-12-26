# Cryptography, Storage, and Wire Formats

This reference specifies the on-disk encrypted formats, key hierarchy, `SQLCipher` schema, and network wire contracts implemented in `macrodoc-vault` and `macrodoc-engine`.

## 1. Key Hierarchy and Lock Lifecycle (`macrodoc-vault::keystore_bridge`)

- **Tier 1 (`WhenUnlocked`):** Hardware `KEK_vault` (`Apple Secure Enclave` P-256 ECIES / `Android StrongBox` AES-256-GCM) unwraps the 32-byte root secret `K_vault` into `mlock`-pinned `Zeroizing` RAM.
- **`HKDF-SHA256` subkeys derived from `K_vault`:**
  - `K_db` -> `SQLCipher` raw 256-bit hex key (`PRAGMA key = "x'<64_hex>'"`, `kdf_iter = 1`, `< 3 ms` open).
  - `K_cas` -> `MDOCSTR2` key for content-addressed encrypted PDFs and previews under `vault/cas/sha256/<ab>/<cd>/`.
  - `SK_ingress` -> `X25519` private key paired with `staged_ingress/pk_ingress.pub` for decrypting `MDOCHPK1` share imports and background sync receipts on unlock.
- **Tier 2 (`AfterFirstUnlock`):** Hardware `KEK_outbox` wraps ephemeral per-job 256-bit `K_job` keys inside `outbox_spool/outbox.sqlite` (72-hour TTL, shredded with `PRAGMA secure_delete = ON` + `wal_checkpoint(TRUNCATE)` on remote ACK while `K_vault` remains zeroed).
- **Outbox metadata (`sealed_job_meta`):** Holds the title, date, and tags of a pending upload. `AES-256-GCM` seals it under an `HKDF-SHA256` subkey of `K_job` (info string `macrodoc.v1.outbox.meta.seal`), with the job ID as associated data. The outbox clears it together with `K_job`.
- **Volatile spool key:** Ephemeral capture overflow spools encrypt under a RAM-only `K_spool` (`512 MiB` disk cap; crash-leftover `spool_*.mdocstr*` files sweep on startup).
- **Lock timing:** `0 s` immediate volatile-verified zero-wipe on screen lock (`< 5 ms`), `15 s` unlocked app-switch grace timer.
- **Keychain scoping on iOS:** Every `SecItem*` entry uses `kSecAttrService = "com.sealambda.macrodoc.v1.<vault_uuid>"`, `*ThisDeviceOnly`, and `NSFileProtectionComplete` on `vault/`; `Macrodoc-Sideload` omits `kSecAttrAccessGroup` and keeps `vault_uuid.txt` synchronized across recovery restores.

## 2. Encrypted File Formats

| Magic / Format | Primitives | Chunking & Authentication | Usage |
| :--- | :--- | :--- | :--- |
| **`MDOCSTR2`** (`mdocstr2.rs`) | `AES-256-GCM` (`aws-lc-rs`) with pre-expanded keys | `64 KiB` `STREAM AEAD` chunks; the plaintext SHA-256 is part of the key derivation, and `MdocStreamWriter` and full reads verify it; zero decrypted file-backed `mmap` | `CAS` blobs, `outbox_spool/jobs/<id>/payload.sealed`, volatile overflow spools |
| **`MDOCHPK1`** (`hpke_ingress.rs` & `CryptoKit.HPKE`) | `RFC 9180` `DHKEM(X25519, HKDF-SHA256)`, `HKDF-SHA256`, `ChaCha20-Poly1305` | Constant-RAM `64 KiB` chunk framing with truncated-chunk rejection | Share-extension imports and locked-screen sync ACK receipts (`staged_ingress/*.hpke`) |
| **`MDOCBAK1`** (`recovery_backup.rs`) | Offline 256-bit `KEK_recovery` + `tar` + `zstd` + `MDOCSTR2` | Constant-RAM streaming export and restore | Full vault + key recovery after `errSecItemNotFound (-25300)` or device migration |

## 3. Vault Database (`SQLCipher` Schema v3)

- Stored at `vault/db/macrodoc.sqlite` under `K_db` with `WAL` mode, `PRAGMA secure_delete = ON`, and `batch_uuid`-idempotent `save_batch`. `outbox.sqlite` sets the same PRAGMA to scrub wrapped `K_job` keys on ACK.
- **Versions:** A build opens only vaults of its own schema version. There is no migration before the first release, so a test installation with an older vault needs a reinstall.
- **Search (`macrodoc-vault::search`):** Contentless-delete `FTS5` (`content='', contentless_delete=1`) fused with trigram matching through Reciprocal Rank Fusion (`score(d) = 1/(60 + r_fts(d)) + 1/(60 + r_tri(d))`). The schema omits semantic vector tables (`sqlite-vec`).
- **Previews:** Lossless `WebP` (`image-webp`) thumbnails stored encrypted inside CAS; decrypted thumbnail slices remain pinned by `Arc<Vec<u8>>` until `macrodoc_frame_plane_release_page_thumbnail`.
- **Two-phase CAS commit (`cas.rs`):** Atomic rename commits paired with off-UI `sweep_orphans` and SHA-256 verification on open.

## 4. `Paperless-ngx` Wire Contract (`macrodoc-engine::sync_paperless`)

- **Version negotiation:** Sends `Accept: application/json; version=10`, stepping down deterministically (`9 -> 7 -> 6`) on `406`. Probes `GET /api/` with fallback to `GET /api/tags/?page_size=1` for `Paperless-ngx v3.6.0` (which redirects `/api/` to `schema/view/` HTML).
- **Uploads (`POST /api/documents/post_document/`):** Streams `64 KiB` `multipart/form-data` with explicit `Content-Length` (`Part::stream_with_length` for `granian` ASGI servers) and repeated `tags` form parts. The title, date, and tags come from `sealed_job_meta`, so `K_vault` stays locked. Sends inline JSON `custom_fields` (using `extra_data.select_options[].id` for `select` fields) on `X-Version >= 2.19.0`, or post-consume `PATCH /api/documents/<id>/` on `< 2.19.0`.
- **Pagination and taxonomy safety:** Enforces same-origin checks on `page.next` pagination URLs. Never calls `POST /api/tags/` unless the user explicitly approves tag creation or the tag is `macrodoc:ocr-review-needed` or `macrodoc:ocr-pending`.
- **Two-stage `upload_uncertain` recovery:** On mid-POST socket drops after `bytes_sent_on_wire > 0`, queries unacknowledged `consume_file` tasks (handling `v10` paginated lowercase envelopes versus `<= v9` bare uppercase arrays) to adopt a matching `task_file_name`. Otherwise, it checks `remote.checksum == job.pdf_sha256` (top-level `checksum` and `v3.x` `versions[].checksum`, rejecting Trash duplicates) before acknowledging through `POST /api/tasks/acknowledge/` with `{"tasks": [task.id]}`.

## 5. Stateless `Git Smart HTTP(S) + LFS` Contract (`macrodoc-engine::sync_git`)

- Pure Rust over `gix-packetline`, `gix-object`, `gix-hash`, `gix-actor`, `zlib-rs`, and in-process `reqwest` + `rustls` (`aws-lc-rs`). Zero `libgit2`, zero `gix-transport`, zero `SSH`.
- **Discovery and fetch:** Speaks Protocol `v2` and `v1` across `SHA-1` and `SHA-256` repositories (including unborn `0000...` bootstrap). Requests `filter blob:none` / `deepen 1` only when advertised, omits `thin-pack`, discards non-config `OBJ_BLOB` streams in `<= 64 KiB` chunks, and trips a `16 MiB` circuit breaker on unexpected full-history packs.
- **Tree layout and `Packfile v2` streaming:** Defaults to date-sharded `inbox/YYYY/MM/YYYY-MM-DD_<slug>_<sha256_8>.pdf` (flat `inbox/` opt-in for mover queues) with 5-byte `"40000"` directory mode and trailing-`'/'` sort order (`git fsck --full --strict` clean). Streams PDF `OBJ_BLOB`s in `128 KiB` constant RAM with RFC 1950 `Z_NO_COMPRESSION` (`0x78, 0x01`, `0.00815%` overhead, zero LZ77 work) and bisects coalesced `max_pack_bytes` on HTTP `413`.
- **Fail-closed `Git LFS` Batch v1:** Inspects `.gitattributes` and `.lfsconfig`, rejecting cross-origin `.lfsconfig` endpoints unless explicitly configured. Isolates pre-signed S3/MinIO upload headers from Git credentials, and enters `terminal_action_required` rather than leaking raw PDFs into Git if LFS is unavailable.

## 6. Model Pack Signing Contract (`macrodoc-engine::model_packs`)

- Deterministic `tar.zst` archives signed with `Ed25519` (`minisign`) whose signed trusted comment binds a single `pack=<pack_id>` token matching `descriptor.pack.pack_id()`.
- LAN mirrors allow strictly `RFC1918` / loopback `http`/`https` without credentials, redirects, or proxies; manifests cap at `2 MiB` and `.pub` files cap at `64 KiB`.
- Verified by streaming SHA-256 + `Ed25519` before opening `zstd`, followed by path sanitization (`sanitize_git_relpath`), per-file SHA-256 checks, `sync_all()`, and atomic `.backup-*` rename rollback.
