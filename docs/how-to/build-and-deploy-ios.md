# How to Build and Deploy iOS

`Macrodoc` builds two native `SwiftUI` app flavors from `apps/ios/project.yml`. [`AGENTS.md`](../../AGENTS.md) invariant 10 states the required iOS, Xcode, and Swift versions.

- **`Macrodoc-Full`:** Includes the pure-Swift `MacrodocShareExt.appex` and App Group ingress for notarized marketplaces and paid Apple Developer accounts. [`AGENTS.md`](../../AGENTS.md) invariant 6 states the extension rule.
- **`Macrodoc-Sideload`:** A single-App-ID build with no extension and no App Group, for free Personal Team accounts, `SideStore`, and `AltStore Classic`. [`AGENTS.md`](../../AGENTS.md) invariant 11 states the packaging rule.

## 1. Build Both iOS Targets Offline

On a fresh clone, download the `ONNX Runtime` sources once. The script checks every archive against `packaging/fdroid/ort-deps.sha256`:

```bash
nix develop --command packaging/fdroid/fetch-verified-onnxruntime-deps.sh \
  --download --mirror .direnv/cache/ort-mirror --check-only
```

`m-ios` also bundles the `ppocrv5-base` OCR pack. Build that pack first with `m-models hydrate` and `m-models pack`, as [Provision Model Packs](provision-model-packs.md) describes, or pass `--no-bundle-ocr`.

Inside `nix develop --offline` on macOS:

```bash
m-ios
```

`m-ios` runs the full offline pipeline:

1. Regenerates Swift `UniFFI` bindings (`macrodoc_bindgen_uniffi`).
2. Cross-compiles `libmacrodoc_ffi.a` for `aarch64-apple-ios` with sanitized host Xcode clang (zero Nix compiler flags leaked).
3. Assembles `onnxruntime.framework` from the cached `ONNX Runtime` build. Xcode embeds and signs that framework.
4. Builds `Macrodoc-Full`, `MacrodocTests`, and `Macrodoc-Sideload` with `DerivedData` isolated inside `.direnv/cache/xcode/`.
5. Verifies `Info.plist` (`NSLocalNetworkUsageDescription`, `macrodoc-packs` URL scheme, `Assets.car`, `CFBundleIcons = AppIcon`, `PrivacyInfo.xcprivacy`), zero `Assets.car` inside `MacrodocShareExt.appex`, `onnxruntime.framework` as the only entry in each app's `Frameworks/`, and zero banned symbols (`CoreSpotlight`, `PHPhotoLibrary`, `IndexedEntity`, `URLSessionConfiguration.background`, `-lsqlite3`).

Pass `--bundle-core-cv` to embed SHA-256-verified `core-cv` `.onnx` weights inside the app bundle (default builds bundle only the OCR pack):

```bash
m-ios --bundle-core-cv
```

## 2. Sign and Deploy to a Connected Physical iPhone

Enable Developer Mode on the iPhone and sign in to your Apple ID in Xcode (`Settings -> Accounts`). Store local signing variables inside gitignored `.direnv/secrets/signing.env` (`chmod 600`; see [Configure Release Signing](release-signing.md)); never commit Team IDs, `.p8` keys, or device `UDIDs` (`gitleaks` blocks them).

To run from the Xcode GUI instead, set up [`signing.xcconfig`](release-signing.md#sign-from-the-xcode-gui) and run `m-ios` first. Run `m-ios` again after Rust changes. Xcode embeds and signs `onnxruntime.framework`, but does not rebuild it, `libmacrodoc_ffi.a`, or the Swift bindings. `m-ios-deploy` and `m-hw-ios` need the same `m-ios` outputs.

Dry-run first:

```bash
m-ios-deploy build --dry-run
m-ios-deploy archive --dry-run
```

Build and install `Macrodoc-Full` (`com.sealambda.macrodoc` + `com.sealambda.macrodoc.share`) on a paid organization team, or `Macrodoc-Sideload` (`${IOS_BUNDLE_PREFIX}.sideload`) on a free team:

```bash
m-ios-deploy build --variant full
m-ios-deploy install --variant full --device "<DEVICE_UDID>"
```

Archive `Macrodoc-Full` for TestFlight or App Store Connect using Cloud-Managed Distribution and a least-privilege App Store Connect `.p8` API key. Pass `--upload` to submit directly:

```bash
m-ios-deploy archive
```

To copy signed model packs over USB-C into the app container (defaults to `Macrodoc-Full`; pass `--variant sideload` for `Macrodoc-Sideload`):

```bash
m-ios-deploy stage-packs --device "<DEVICE_UDID>"
```

### Install on Your Own iPhone

This path uses `Macrodoc-Sideload` and works with a free Apple ID. Apple makes free accounts reinstall the app every 7 days.

1. Run `m-ios` as section 1 describes.

2. In Xcode, sign in under **Settings > Accounts** and create an Apple Development certificate.

3. On the iPhone, turn on Developer Mode under **Settings > Privacy & Security**.

4. Find the two values that the commands need. Xcode shows the `UDID` under **Window > Devices and Simulators**. Keychain Access shows the Team ID as the Organizational Unit of the certificate.

5. Build and install the app, with a bundle prefix of your own:

   ```bash
   export DEVELOPMENT_TEAM="<TEAM_ID>"
   export IOS_BUNDLE_PREFIX="com.example.yourname"
   export IOS_DEVICE="<DEVICE_UDID>"
   m-ios-deploy build --variant sideload
   m-ios-deploy install --variant sideload
   ```

6. If iOS refuses to open the app, trust the certificate under **Settings > General > VPN & Device Management**.

## 3. Run Physical iPhone Hardware Profiling (`m-hw-ios`)

Verify the native `XCTest` harness offline:

```bash
m-hw-ios --dry-run
```

Run live `xcodebuild test` (`MemoryMetricsTests` `XCTMemoryMetric` at `4096×5120` `Release`, plus `SqlcipherLinkageTests` verifying `SQLCipher`, `HPKE` drain, and `PDFKit` `Segment Type 39` + `sRGB-v4.icc`) against a connected iPhone:

```bash
m-hw-ios \
  --device "<DEVICE_UDID>" \
  --scheme Macrodoc-Sideload \
  --team "<TEAM_ID>" \
  --bundle-id-prefix "com.example.macrodoc"
```

Pass `--scheme Macrodoc-Full` with a paid Apple Developer account to test the `MacrodocTests` scheme.

## 4. Re-Render and Audit the App Icon (`m-icon`)

The K1 Putty CRT Window Key Cap icon pipeline lives in `python/src/macrodoc_dev/icon/` and `scripts/icon/`, wrapped by `scripts/m-icon.sh` (`m-icon`). It uses 5 SHA-256-pinned `CC0-1.0` PBR and HDRI assets (`ambientCG` and `Poly Haven`) stored outside Git under `.direnv/datasets/cc0-assets/icon-assets/`. Note that `m-icon render` requires `ffmpeg` on `PATH` (or through `MACRODOC_FFMPEG_BIN`) for `Lanczos` down-sampling.

Parametric SA/MT3 key-cap caliper dimensions reference `getclacking/SA-profile-keys-3D-models` (`r3-improved.blend`, `MIT`), which is not loaded at render time.

```bash
m-icon fetch    # Fetch and SHA-256-verify the 5 CC0-1.0 icon assets
m-icon render   # Render 2048x2048 Cycles Metal master -> Lanczos 1024x1024 sRGB PNG
m-icon audit    # Run WCAG 2.2 AAA, APCA, CVD, 400% micro-crops, and iOS mockups
m-icon install  # Verify sips metadata and install AppIcon.png into Assets.xcassets
```
