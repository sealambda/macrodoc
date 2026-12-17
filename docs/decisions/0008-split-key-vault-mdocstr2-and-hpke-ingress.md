# Two-Tier Split-Key Vault, `MDOCSTR2`, and `MDOCHPK1` Ingress

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `crates/macrodoc-vault`, `crates/macrodoc-engine`, `apps/ios`, `apps/android`
- **Amended by:** [ADR-0013](0013-pdfa3u-and-canonical-document-metadata.md)

## Context and Problem Statement

A monolithic `WhenUnlocked` vault blocks unattended overnight background uploads. Placing the entire archive under After-First-Unlock (`AFU`) OS encryption leaves every scanned record exposed after screen lock. Plaintext temp files or decrypted file-backed `mmap` also risk flash forensics leakage.

## Decision Drivers

- Keep the primary archive, `SQLCipher` database, and `CAS` blobs closed and zero-wiped on screen lock (`0 s` wipe, `15 s` unlocked app-switch grace).
- Support unattended background sync for user-approved jobs and locked-screen Share Extension imports without unlocking `K_vault`.
- Support full vault recovery after iOS Keychain loss (`errSecItemNotFound -25300`) or device migration in constant RAM.

## Considered Options

- **Option 1:** Two-tier split-key hierarchy (`WhenUnlocked` `KEK_vault -> K_vault -> HKDF(K_db, K_cas, SK_ingress)` plus `AFU` `KEK_outbox` wrapping 72h `K_job` keys shredded on ACK). Encrypt blobs with `MDOCSTR2` `64 KiB` `STREAM AEAD` (pre-expanded keys, final-chunk SHA-256 auth, zero decrypted file-backed `mmap`). Pair with `RFC 9180` `MDOCHPK1` asymmetric ingress to `PK_ingress`, `SQLCipher` schema v2 (`FTS5` + trigram `RRF`, zero `sqlite-vec`), and streaming `MDOCBAK1` (`.mdocbackup`).
- **Option 2:** Rely solely on OS `AFU` file-based encryption without a `WhenUnlocked` vault key.
- **Option 3:** Keep `sqlite-vec` semantic embeddings and unencrypted SQLite temp files alongside `MDOCSTR2`.

## Decision Outcome

Chosen option: **Option 1**. Separating `WhenUnlocked` archival keys from ephemeral `AFU` per-job upload keys resolves the locked-screen sync paradox. Each job keeps forward secrecy on ACK with zero plaintext flash writes.

### Consequences

- Good, because `MacrodocShareExt` and locked-screen sync receipts seal `MDOCHPK1` payloads with only the 32-byte public `PK_ingress` and drain them on next foreground unlock.
- Good, because dropping `sqlite-vec` and dead `eviction.rs` removed unused vector plumbing and kept `SQLCipher` v2 (`batch_uuid`-idempotent `save_batch`, off-UI `sweep_orphans`) lean and fast (`< 3 ms` open with `kdf_iter = 1`).
- Good, because `NSFileProtectionComplete` protects `vault/` on iOS, and `vault_uuid.txt` + `kSecAttrService` stay synchronized across `.mdocbackup` restores.
- Bad, because users on free Apple IDs who lose a Keychain entry without saving `KEK_recovery` and a `.mdocbackup` archive cannot recover their vault (by cryptographic design).

### Verification Seam

- `cargo nextest run --offline --locked --release -p macrodoc-vault` (`mdocstr2`, `hpke_ingress`, `keystore_bridge`, `recovery_backup`, `cas`, `spool`, `db`, `search`).
- Physical iOS `SqlcipherLinkageTests` (`testBundledSqlcipherRejectsWrongKey`, `testKeystoreStagedIngressRootAndDrain`, `testVaultPdfExportAndBackupStreaming`).
