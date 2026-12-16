# Security Policy

## Supported Versions

`Macrodoc` is currently pre-`1.0` (`v0.1.0`). Security fixes target the `main` branch only, without legacy release branches.

## Reporting a Vulnerability

**Do not open a public GitHub issue for security vulnerabilities.**

Report vulnerabilities privately through **GitHub Private Vulnerability Reporting**:

- <https://github.com/sealambda/macrodoc/security/advisories/new>

Include:

1. Affected crate, mobile target, or script path and commit SHA.
2. Concrete reproduction steps or proof-of-concept test (never attach private personal scans, real API tokens, Apple Developer Team IDs, or physical device `UDIDs`).
3. An impact assessment against the threat model ([Security and Threat Model](docs/explanation/security-and-threat-model.md)).

Maintainers aim to acknowledge private advisories within 7 days and coordinate a fix before public disclosure. `Macrodoc` is a volunteer FOSS project and does not offer a financial bug bounty program.

## In-Scope Security Boundaries

Maintainers treat violations of the following boundaries as security bugs:

- **Cryptographic storage and key lifecycle (`macrodoc-vault`):** `MDOCSTR2` `STREAM AEAD`, `MDOCHPK1` `RFC 9180` ingress, `MDOCBAK1` backups, and `K_vault` zero-wipe (`0 s` screen lock / `15 s` grace). Also in scope: `SQLCipher` (`aws-lc-rs`) key handling and plaintext flash or decrypted file-backed `mmap` leakage.
- **Hostile document and input parsing (`macrodoc-engine`, `macrodoc-imaging`):** `hayro-syntax` PDF bomb/script/action bypasses (`64 MiB` / `100:1` / `500`-page limits, malformed `xref` panics), silent `JBIG2` `Segment Type 39` corruption, `RTLO` / path-traversal escapes in `sanitize_git_relpath`, or automatic barcode URL execution.
- **Network and supply-chain verification (`macrodoc-engine`):** `rustls` TLS/CA/`SPKI`-pin bypasses, pre-connect DNS `SSRF` escapes, and cross-origin pagination or redirect leaks. Also in scope: credential exposure across origins, or `Ed25519` / `minisign` (`pack=<id>`) signature bypasses.
- **FFI/JNI memory safety and OS leakage (`macrodoc-ffi`, `apps/ios`, `apps/android`):** Uncaught panics or memory-safety bugs across `extern "C"` / `JNI` boundaries, unintended OS backup / photo-roll / `CoreSpotlight` / `AppSearch` / `nsurlsessiond` / `dataSync` leakage, or `MacrodocShareExt` key exposure.

## Out of Scope

- Live root or kernel compromise executing *while* the user actively unlocks and views documents in memory.
- Coerced biometric or device PIN unlock under physical duress.
- Third-party vulnerabilities in user-operated `Paperless-ngx` or `Git` servers outside `Macrodoc` client code.

## Audit Status

`Macrodoc` has undergone internal adversarial code reviews and automated offline static analysis (`cargo-deny` with pinned RustSec advisories, `clippy`, `ast-grep`, `gitleaks`, `swiftlint`, `detekt`, `ruff`). No independent external third-party cryptographic audit exists yet.
