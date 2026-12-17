# Distribution and Platform Sovereignty

`Macrodoc` builds reproducibly from source and installs without centralized app stores or proprietary mobile SDKs. The sections below also document real platform constraints candidly.

## 1. Android 17 Channels (`Obtainium`, `F-Droid`, Direct `adb`)

- **Reproducible source builds:** Every `arm64-v8a` `API 37` release APK builds offline (`m-android`), pinning 100% of Gradle SHA-256 digests in `apps/android/gradle/verification-metadata.xml` (`dependenciesInfo.includeInApk = false`). Each build verifies `0x4000` (`16 KiB`) ELF alignment, `zipalign -P 16`, and dual-build `diffoscope` parity.
- **`Obtainium` (`packaging/obtainium/macrodoc.json`):** Tracks tagged GitHub releases directly once maintainers publish `v1.0.0`.
- **F-Droid (`packaging/fdroid/`):** Upstream submission currently waits on three concrete blockers in [`packaging/fdroid/README.md`](../../packaging/fdroid/README.md). First, upstream `fdroidserver` needs `API 37` + `NDK r30 LTS` support and Debian verification of the offline ORT mirror build. Second, the recipe needs pinned SHA-256 digests for converged clean-room `core-cv` weights and the release signing key.
- **Self-compiled builds and Android Advanced Protection Mode (`AAPM`):** Developers can always install local builds through `adb install`, or complete Android 17's on-device unverified-developer flow. When `AdvancedProtectionManager.isAdvancedProtectionEnabled()` is true, `Macrodoc` surfaces a local diagnostic notice advising `adb install` or temporarily pausing `AAPM` during updates.

## 2. iOS 27 Channels and Dual-IPA Strategy

`Macrodoc` ships two deterministic iOS targets (`packaging/altstore/source.json`, currently holding `"versions": []` until maintainers tag `v1.0.0`):

1. **`Macrodoc-Full.ipa`:** Targets paid `$99/yr` Apple Developer accounts and notarized third-party marketplaces. Supported regions include `AltStore PAL` in the EU (DMA), Japan (MSCA), and Brazil (CADE). It includes `MacrodocShareExt.appex` and App Group ingress.
2. **`Macrodoc-Sideload.ipa`:** Targets free Personal Team Apple IDs (`SideStore`, `AltStore Classic`, Personal-Team Xcode) globally. Consumes **strictly 1 App ID** (zero `.appex`, zero App Groups, omitted `kSecAttrAccessGroup`).

### Free-Apple-ID Entitlement Degradation Matrix

| iOS 27 Capability | `Macrodoc-Full.ipa` (Notarized / Paid ADP) | `Macrodoc-Sideload.ipa` (Free Personal Team) | Deterministic Runtime Behavior |
| :--- | :--- | :--- | :--- |
| **`increased-memory-limit`** | Granted | Often stripped by free signers | `MemoryGovernor` caps active dirty RSS at `<= 418 MiB` (`207.7 MiB` measured steady-state at `4096×5120`), never relying on elevated GiB ceilings |
| **App Extensions (`MacrodocShareExt`) & 10-App-ID Quota** | Included (`132.8 KiB` pure-Swift `CryptoKit.HPKE`, `<= 28 MiB` RSS) | Omitted so free accounts spend only 1 App ID | Registers `CFBundleDocumentTypes` (`LSSupportsOpeningDocumentsInPlace = YES`) for `"Open in Macrodoc"` (sealing with `HPKE` before unlock) plus in-app `UIDocumentPickerViewController` / `PHPickerViewController` |
| **App Groups (`application-groups`)** | Granted (`staged_ingress/` drop box only) | Stripped | `vault/` and `outbox_spool/` always live in the main app's private `Application Support/macrodoc/` container |
| **Keychain & Secure Enclave** | Full `SEP` P-256 hardware keys | Single-app default Keychain; missed 7-day refresh or Apple ID change causes `errSecItemNotFound (-25300)` | Omits `kSecAttrAccessGroup`, namespaces every item with `kSecAttrService = "com.sealambda.macrodoc.v1.<vault_uuid>"`, and provides opt-in 256-bit `KEK_recovery` + `.mdocbackup` (`MDOCBAK1`) recovery |
| **`BGTaskScheduler`** | Reliable overnight Wi-Fi + charger runs | Free signers might rewrite bundle IDs without rewriting `BGTaskSchedulerPermittedIdentifiers` (`Code=3`) | Reads permitted identifiers dynamically from `Info.plist`, drains immediately through `beginBackgroundTask` (`~30 s`), and auto-resumes on `sceneWillEnterForeground` + `NWPathMonitor` |
| **Push (`APNs`), `iCloud`, Associated Domains** | Unused | Stripped | Zero impact; `Macrodoc` uses none of these services |

> [!NOTE]
> Running inside `LiveContainer` shares a single host process and Keychain container across guest apps and disables `BGTaskScheduler`. `Macrodoc` detects `LiveContainer` at runtime, scopes Keychain services per `vault_uuid`, and treats it strictly as an experimental reduced-isolation environment.
