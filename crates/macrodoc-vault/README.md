# `macrodoc-vault`

Authenticated streaming encryption (`MDOCSTR2`), `RFC 9180` `HPKE` ingress (`MDOCHPK1`), `HKDF-SHA256` split-key lifecycle, streaming `.mdocbackup` archives (`MDOCBAK1`), encrypted scratch spooling, and the `SQLCipher` + `FTS5` content-addressed vault.

## Workspace Tier and Safety

- **DAG tier:** Tier 1 (depends only on `macrodoc-imaging`).
- **Unsafe policy:** Workspace `unsafe_code = "deny"`, with narrow `// SAFETY:`-documented `unsafe` blocks strictly for `mlock`/`munlock`, `mmap`/`madvise` anonymous RAM slabs, volatile key `zeroization`, iOS `task_vm_info`, and the `SQLCipher` `aws-lc-rs` crypto provider bridge.

## Module Map

| Module | Responsibility | Key Invariant |
| :--- | :--- | :--- |
| `mdocstr2` | `STREAM AEAD` (`XChaCha20-Poly1305` from `chacha20poly1305` / `AES-256-GCM` from `aws-lc-rs`) writer, sequential reader, and random reader | Chunk size and authentication rules in [`AGENTS.md`](../../AGENTS.md) invariant 7 |
| `hpke_ingress` | Constant-RAM `X25519` + `ChaCha20-Poly1305` `MDOCHPK1` file sealing from POSIX `fd` | Sealed with public `PK_ingress` while the vault stays locked |
| `keystore_bridge` | `K_vault -> HKDF(K_db, K_cas, SK_ingress)` derivation, `KEK_outbox` wrapping, lock timers | `0 s` screen-lock zero-wipe, `15 s` unlocked app-switch grace, volatile byte verification |
| `recovery_backup` | Constant-RAM streaming `MDOCBAK1` (`tar` + `zstd` + `MDOCSTR2`) export and restore | Recovers vault keys and CAS blobs after Keychain loss (`errSecItemNotFound`) |
| `spool` | `512 MiB`-capped encrypted overflow spool and `16 KiB` page-aligned anonymous RAM slabs | Startup sweeps crash-leftover `spool_*.mdocstr*` files automatically |
| `cas` | Crash-safe two-phase content-addressed blob store with startup orphan sweep | Atomic rename commits; verifies stored blob SHA-256 on open |
| `db` / `search` | `SQLCipher` v3 schema (`kdf_iter = 1`), lossless WebP thumbnails, and `FTS5` + trigram `RRF` search | `batch_uuid`-idempotent document writes and sanitized `FTS5` queries |
| `sqlcipher_provider` | `aws-lc-rs` crypto provider registration for non-Apple `SQLCipher` targets | Zero `OpenSSL` linkage across Android, Linux, and macOS ([`AGENTS.md`](../../AGENTS.md) invariant 5) |

## Key Contracts and Non-Goals

- Never leave plaintext document pixels, PDFs, or decrypted SQLite pages in unencrypted files or file-backed `mmap`. See [ADR-0008](../../docs/decisions/0008-split-key-vault-mdocstr2-and-hpke-ingress.md).
- Keep capture orchestration, network transport, sync protocols, and FFI exports in `macrodoc-engine` and `macrodoc-ffi`.

## Verification

```bash
cargo nextest run --offline --locked --release -p macrodoc-vault
RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps -p macrodoc-vault
```
