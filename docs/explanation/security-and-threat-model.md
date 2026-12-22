# Security and Threat Model

`Macrodoc` protects scanned financial, legal, identity, and medical archives against physical seizure, silent OS cloud or AI harvesting, hostile inputs, and untrusted networks.

## 1. Protected Asset Tiers

| Tier | Protected Assets |
| :--- | :--- |
| **Tier 0 (Document Contents)** | Archival PDFs, volatile `48–50 MP` capture spools, WebP page previews, and `FTS5` search postings |
| **Tier 1 (Long-Lived Credentials)** | `Paperless-ngx` API tokens, proxy auth headers, `mTLS` private keys, `Git` HTTPS personal access tokens, custom root `CAs`, and `SPKI` pins |
| **Tier 2 (Metadata & Routing)** | Mirrored correspondent/tag taxonomies (for example medical or tax tag names), home-server URLs (`*.ts.net`), and outbox job manifests |

## 2. Adversary Profiles and Defenses

### Physical Seizure and After-First-Unlock (`AFU`) Forensics

- **Two-tier split-key envelope:** Keeping the entire vault under `AFU` exposes documents after a screen lock. Keeping sync keys strictly under `WhenUnlocked` breaks unattended background uploads. `Macrodoc` splits keys across two hardware tiers:
  - **Tier 1 (`WhenUnlocked`):** `K_vault` unwraps inside `Apple Secure Enclave` or `Android StrongBox`, derives `K_db`, `K_cas`, and `SK_ingress`, and zeroes out in `mlock`-pinned RAM on screen lock. [ADR-0008](../decisions/0008-split-key-vault-mdocstr2-and-hpke-ingress.md) records the lock timing.
  - **Tier 2 (`AfterFirstUnlock`):** Only user-approved outbound jobs pre-seal into `outbox_spool/jobs/<id>/payload.sealed` (`MDOCSTR2`) under an ephemeral per-job `K_job` wrapped by `KEK_outbox`. [ADR-0008](../decisions/0008-split-key-vault-mdocstr2-and-hpke-ingress.md) records the key lifetime. On remote `ACK`, the background worker zeroes `K_job`, scrubs `wrapped_job_key`, deletes `payload.sealed`, and drops a `128 B` `MDOCHPK1` receipt sealed to `PK_ingress` for draining on next unlock.
- **No plaintext flash or decrypted `mmap`:** Overflow capture spools encrypt with volatile RAM-only `K_spool`. The architecture bans decrypted file-backed `mmap`, and temporary RAM slabs use anonymous pages cleared before release. [`AGENTS.md`](../../AGENTS.md) invariant 7 states the storage rules.

### Silent OS Cloud, Photo-Roll, and AI Harvesting

- **Zero backup leakage:** iOS applies `NSFileProtectionComplete` and `NSURLIsExcludedFromBackupKey = true` on `vault/` with `*ThisDeviceOnly` Keychain classes. Android sets `android:allowBackup="false"` and excludes all five domains across `<cloud-backup>` and `<device-transfer>` in `data_extraction_rules.xml`.
- **Zero OS indexing or photo-roll pollution:** The builds exclude every OS search-indexing and photo-library API, enforced by `swiftlint`, `m-ios`, and `m-check`. [`AGENTS.md`](../../AGENTS.md) invariant 11 lists the excluded APIs.
- **Screen and clipboard shielding:** iOS covers the task switcher with an opaque solid `UIWindow` on `sceneWillResignActive`; Android calls `setRecentsScreenshotEnabled(false)` unconditionally. Clipboard copies expire after `60 s` and stay local-only (`[.localOnly: true]` on iOS, `EXTRA_IS_SENSITIVE` on Android).

### Hostile Inputs (Barcodes, Shared PDFs, Unicode Paths)

- **Inert barcodes:** Decoded barcodes never trigger `openURL` or `ACTION_VIEW` automatically; dangerous schemes (`javascript:`, `file:`, `intent:`, `shortcuts:`, `tel:`, `sms:`) display strictly as inert text, and `https://` requires confirmation showing the decoded ASCII/`Punycode` host.
- **Sandboxed PDF imports:** `macrodoc-engine::pdf_import` audits every imported PDF through pure-Rust `hayro-syntax` (`64 MiB` max file/stream, `100:1` decompression bomb ceiling, `500`-page ceiling, `< 50 ms` malformed `xref` rejection) and strips `/JS`, `/OpenAction`, `/AA`, and `/Launch`.
- **Path traversal and `RTLO` defense:** `sanitize_git_relpath` enforces Unicode NFC, strips ASCII controls and bidirectional overrides (`U+202A..=U+202E`, `U+2066..=U+2069`), and blocks `..`, `\`, `.git*`, and Windows reserved device names.

### Untrusted Networks, TLS Downgrades, and `SSRF`

- **In-process `rustls` (`aws-lc-rs`) only:** The app disables out-of-process `URLSessionConfiguration.background` (`nsurlsessiond`) so plaintext multipart PDFs never spill to NAND flash. Custom root `CAs` and `SPKI` pins stay enforced inside Rust. [`AGENTS.md`](../../AGENTS.md) invariant 11 states the transport rule.
- **Strict origin and DNS checks:** Outbound sync rejects plaintext `http://` (except explicit `RFC1918`/loopback LAN model mirrors) and blocks cross-origin redirects and pagination (`Paperless` `page.next`). Pre-connect DNS filtering blocks loopback, link-local, and the `Tailscale` local daemon (`100.100.100.100`).

## 3. Explicit Non-Goals

- **Unlocked live kernel or root compromise:** A root implant running *while the user unlocks and inspects a document* can read live RAM and frame buffers. `Macrodoc` protects at-rest and post-lock `AFU` state, not live OS kernel compromise.
- **Coerced unlock:** Biometric or device PIN unlock under physical coercion exposes the active vault.
- **Independent third-party security audit:** `Macrodoc` has undergone internal adversarial reviews and static SAST hardening, not an independent external cryptographic audit. See [`SECURITY.md`](../../SECURITY.md) for reporting vulnerabilities.
