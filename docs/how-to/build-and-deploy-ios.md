# How to Build and Deploy iOS

`Macrodoc` builds two native `iOS 27.0+` (`Xcode 27`, `Swift 6.4`, `SwiftUI`) app flavors from `apps/ios/project.yml`:

- **`Macrodoc-Full`:** Includes `MacrodocShareExt.appex` (pure-Swift `CryptoKit.HPKE`, zero `libmacrodoc_ffi.a` linkage) and App Group ingress for notarized marketplaces and paid Apple Developer accounts.
- **`Macrodoc-Sideload`:** Strictly `1-App-ID`, zero `.appex`, zero App Groups, and omitted `kSecAttrAccessGroup` for free Personal Team accounts, `SideStore`, and `AltStore Classic`.

## 1. Build Both iOS Targets Offline

Inside `nix develop --offline` on macOS:

```bash
m-ios
```

`m-ios` runs the full offline pipeline:

1. Regenerates Swift `UniFFI` bindings (`macrodoc_bindgen_uniffi`).
2. Cross-compiles `libmacrodoc_ffi.a` for `aarch64-apple-ios` with sanitized host Xcode clang (zero Nix compiler flags leaked).
3. Generates `apps/ios/Macrodoc.xcodeproj` from `apps/ios/project.yml` using `xcodegen`.
4. Builds `Macrodoc-Full`, `MacrodocTests`, and `Macrodoc-Sideload` with `DerivedData` isolated inside `.direnv/cache/xcode/`.
5. Verifies `Info.plist` (`NSLocalNetworkUsageDescription`, `macrodoc-packs` URL scheme, `Assets.car`, `CFBundleIcons = AppIcon`), zero `Assets.car` inside `MacrodocShareExt.appex`, and zero banned symbols (`CoreSpotlight`, `PHPhotoLibrary`, `IndexedEntity`, `URLSessionConfiguration.background`, `-lsqlite3`).

Pass `--bundle-core-cv` to embed SHA-256-verified `core-cv` `.onnx` weights inside the app bundle (default builds omit all `.onnx` blobs):

```bash
m-ios --bundle-core-cv
```

## 2. Sign and Deploy to a Connected Physical iPhone

Enable Developer Mode on the iPhone and sign in to your Apple ID in Xcode (`Settings -> Accounts`). Locate your 10-character `DEVELOPMENT_TEAM` and device `UDID` (never commit either identifier; `gitleaks` blocks them).

Dry-run first:

```bash
m-ios-deploy build --dry-run
```

Build and then install `Macrodoc-Sideload` onto a USB-connected iPhone through `xcrun devicectl` (custom `IOS_BUNDLE_PREFIX` applies only to `--variant sideload`, deriving bundle ID `${IOS_BUNDLE_PREFIX}.sideload`):

```bash
DEVELOPMENT_TEAM="<TEAM_ID>" IOS_BUNDLE_PREFIX="com.example.macrodoc" \
  m-ios-deploy build --variant sideload
m-ios-deploy install --variant sideload --device "<DEVICE_UDID>"
```

To copy signed model packs over USB-C into the app container (`${IOS_BUNDLE_PREFIX}.sideload`; omit `--variant sideload` for `Macrodoc-Full`):

```bash
IOS_BUNDLE_PREFIX="com.example.macrodoc" \
  m-ios-deploy stage-packs --variant sideload --device "<DEVICE_UDID>"
```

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
