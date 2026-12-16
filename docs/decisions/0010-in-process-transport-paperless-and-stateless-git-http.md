# In-Process `rustls`, `Paperless-ngx`, and Stateless `Git Smart HTTP + LFS`

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `crates/macrodoc-engine`, `crates/macrodoc-ffi`, `scripts/m-services.sh`

## Context and Problem Statement

Out-of-process OS transfer daemons (`nsurlsessiond`) spill plaintext PDFs to flash and bypass custom home-server TLS profiles. Meanwhile, `libgit2` pulls `GPL-2.0` / `libssh2` and lacks `filter=blob:none`, and maintaining a second `SSH` (`russh`) transport duplicated auth and test complexity.

## Decision Drivers

- Enforce zero plaintext flash spill and full home-server TLS control (custom root `CAs`, `SPKI` pins, `Tailscale`, pre-connect DNS `SSRF` filtering).
- Eliminate `libgit2`, `OpenSSL`, `nsurlsessiond`, Android `foregroundServiceType="dataSync"`, and unused `SSH` transport code.
- Guarantee crash-safe, duplicate-free sync across mid-POST socket drops (`upload_uncertain`) in `128 KiB` constant Git pack RAM.

## Considered Options

- **Option 1:** Run all network sync in-process through `reqwest` + `rustls` (`aws-lc-rs`) across iOS `beginBackgroundTask`/`BGTaskScheduler` and Android `WorkManager` + `UIDT`. Implement `Paperless-ngx` API v10/v9 (same-origin pagination checks, explicit tag-creation guard, two-stage `upload_uncertain` reconciler) and stateless `Git Smart HTTP(S)` (`gix-*`, `128 KiB` `Packfile v2` store-mode streaming, `16 MiB` breaker, fail-closed `Git LFS` Batch v1).
- **Option 2:** Keep dual `Smart HTTPS` + `SSH` (`russh` / `ssh-key` / `p256`) Git transports.
- **Option 3:** Delegate uploads to iOS `URLSessionConfiguration.background` (`nsurlsessiond`) and Android `dataSync` foreground services, or link `libgit2`.

## Decision Outcome

Chosen option: **Option 1**. Dropping `SSH`/`russh` removed `~2,580` lines plus `russh`, `ssh-key`, `p256`, and `pkgs.openssh`. Unified in-process `rustls` gives identical SSRF, TLS pinning, and `Retry-After` full-jitter backoff semantics across `Paperless-ngx` and `Git`.

### Consequences

- Good, because `Paperless-ngx v3.6.0` compatibility (fallback `GET /api/tags/?page_size=1`, explicit `Content-Length`, `versions[].checksum`) and `Git` `SHA-1`/`SHA-256` + `LFS` E2E run reproducibly inside `m-services e2e`.
- Good, because `AndroidManifest.xml` never declares `foregroundServiceType="dataSync"` (checked by `m-check` `xmllint`), avoiding Android 15–17 6-hour foreground service crashes.
- Bad, because bare-SSH-only Git servers without Smart HTTP(S) are not supported; users sync through `HTTPS` (`GitHub`, `GitLab`, `Forgejo`, `Gitea`, or a reverse-proxied `git-http-backend`).

### Verification Seam

- `m-check` (`xmllint` `dataSync` guard, `.swiftlint.yml` `forbidden_ios_privacy_apis`, `macrodoc-engine` `transport_tls` / `sync_paperless` / `sync_git` / `outbox` tests).
- `m-services e2e` (`live_paperless_e2e`, `live_git_http_lfs_e2e`, `git fsck --full --strict`).
