# How to Configure Release Signing

`Macrodoc` separates public build definitions from local signing credentials. Keep all keys and signing environment files inside gitignored `.direnv/secrets/` (`chmod 700` directory, `chmod 600` files). Never commit `.p8`, `.p12`, `.jks`, `.pem`, or `signing.env` files (`lefthook` and `gitleaks` block them).

Run `just verify-all` on the release commit before you sign it. `m-check` alone does not test the exact build that ships.

## Canonical Identifiers

| Surface | Identifier | Capabilities or Notes |
| :--- | :--- | :--- |
| iOS `Macrodoc-Full` | `com.sealambda.macrodoc` | `App Groups` (`group.com.sealambda.macrodoc`) and `Increased Memory Limit` |
| iOS `MacrodocShareExt` | `com.sealambda.macrodoc.share` | `App Groups` (`group.com.sealambda.macrodoc`) |
| iOS `Macrodoc-Sideload` | `com.sealambda.macrodoc.sideload` | `1-App-ID`, zero `.appex`, zero `App Groups` |
| iOS `App Group` | `group.com.sealambda.macrodoc` | Shared encrypted `HPKE` ingress container |
| iOS `Keychain Access Group` | `$(AppIdentifierPrefix)com.sealambda.macrodoc` | Shared `WhenUnlocked` / `AFU` key separation |
| Android `applicationId` / `namespace` | `com.sealambda.macrodoc` | Direct Rust `JNI`, `arm64-v8a`, `API 37` |

## 1. Local Signing File Contract (`.direnv/secrets/signing.env`)

Create the isolated secrets directory and a `chmod 600` environment file:

```bash
umask 077
mkdir -p .direnv/secrets
chmod 700 .direnv/secrets
```

`m-ios-deploy`, `m-hw-ios`, and `m-android --sign` / `--aab` read allowlisted keys from `.direnv/secrets/signing.env` without `eval` or `source`:

```dotenv
DEVELOPMENT_TEAM='<APPLE_TEAM_ID>'
IOS_BUNDLE_ID='com.sealambda.macrodoc'
IOS_DEVICE='<DEVICE_UDID>'
ASC_API_KEY_PATH='/abs/path/.direnv/secrets/AuthKey_<KEY_ID>.p8'
ASC_API_KEY_ID='<KEY_ID>'
ASC_API_ISSUER_ID='<ISSUER_UUID>'
ANDROID_APPLICATION_ID='com.sealambda.macrodoc'
MACRODOC_ANDROID_KEYSTORE='/abs/path/.direnv/secrets/macrodoc-play-upload.p12'
MACRODOC_ANDROID_KEYSTORE_PASSWORD='$UPLOAD_KEYSTORE_PASSWORD'
MACRODOC_ANDROID_KEY_ALIAS='macrodoc-play-upload'
MACRODOC_ANDROID_KEY_PASSWORD='$UPLOAD_KEYSTORE_PASSWORD'
```

Default `m-android` runs ignore these variables so unsigned release `APKs` remain bit-for-bit reproducible.

### Sign from the Xcode GUI

Xcode does not read `signing.env`. `apps/ios/Signing.xcconfig` includes the gitignored `.direnv/secrets/signing.xcconfig` when it exists, so set the same Team ID there without quotes:

```bash
(umask 077 && echo 'DEVELOPMENT_TEAM = <APPLE_TEAM_ID>' > .direnv/secrets/signing.xcconfig)
```

Do not select a team in **Signing & Capabilities**: Xcode writes it to `project.pbxproj`, and `gitleaks` blocks the commit. Change shared build settings in `apps/ios/project.yml` and regenerate with `xcodegen`.

## 2. Apple Developer and App Store Connect

`Macrodoc` uses per-developer `Apple Development` certificates plus `Apple Cloud-Managed Distribution` (`CODE_SIGN_STYLE=Automatic`) and a least-privilege `App Manager` `.p8` key. Do not export or share `.p12` distribution private keys between developer machines.

1. Sign in to `Xcode` (`Settings -> Accounts`) with your organization Apple account and create a personal `Apple Development` certificate in `Keychain`.
2. In Apple Developer Portal, register the `App Group` (`group.com.sealambda.macrodoc`) and explicit `App IDs` (`com.sealambda.macrodoc` and `com.sealambda.macrodoc.share`) with the capabilities in the table above.
3. In `App Store Connect`, create the `iOS` app record (`com.sealambda.macrodoc`, SKU `com.sealambda.macrodoc`).
4. Open **Users and Access -> Integrations -> App Store Connect API -> Team Keys** and generate an **App Manager** key (never `Admin`). Download `AuthKey_<KEY_ID>.p8` once and save it at `.direnv/secrets/AuthKey_<KEY_ID>.p8` (`chmod 600`).
5. Save `DEVELOPMENT_TEAM`, `ASC_API_KEY_PATH`, `ASC_API_KEY_ID`, and `ASC_API_ISSUER_ID` in `.direnv/secrets/signing.env`.
6. Verify local device signing, hardware tests, and App Store archive export inside `nix develop --offline`:

```bash
m-ios-deploy build --variant full
m-ios-deploy install --variant full
m-hw-ios --scheme Macrodoc-Full
m-ios-deploy archive
```

`m-ios-deploy archive` exports an `IPA` with `Xcode` Cloud-Managed Distribution. Pass `--upload` to submit that `IPA` to `TestFlight` using `xcrun altool` and your least-privilege `App Manager` `.p8` key. Before the first store upload, verify export compliance (`ITSAppUsesNonExemptEncryption`) for bundled cryptography (`rustls`, `aws-lc-rs`, `SQLCipher`, `HPKE`).

## 3. Google Play Two-Key Signing (`PEPK` + Rotatable Upload Key)

Separate the permanent release identity from the daily upload key. `Google Play` and `GitHub` / `Obtainium` releases then share one signing certificate, while a lost laptop only requires rotating the upload key.

Inside `nix develop --offline` (using pinned `JDK 21` `keytool`):

1. Generate the offline `RSA-4096` `PKCS12` **Master Release Key** and store it plus its passphrase in your organization cold vault:

```bash
keytool -genkeypair -noprompt \
  -keystore .direnv/secrets/macrodoc-release-master.p12 \
  -storetype PKCS12 -alias macrodoc-release \
  -keyalg RSA -keysize 4096 -sigalg SHA256withRSA -validity 10000 \
  -dname "CN=Macrodoc Release, O=Sealambda GmbH, C=CH"
chmod 600 .direnv/secrets/macrodoc-release-master.p12
```

2. Generate the rotatable **Play Upload Key**:

```bash
keytool -genkeypair -noprompt \
  -keystore .direnv/secrets/macrodoc-play-upload.p12 \
  -storetype PKCS12 -alias macrodoc-play-upload \
  -keyalg RSA -keysize 4096 -sigalg SHA256withRSA -validity 10000 \
  -dname "CN=Macrodoc Play Upload, O=Sealambda GmbH, C=CH"
chmod 600 .direnv/secrets/macrodoc-play-upload.p12
```

3. Export the public upload certificate:

```bash
keytool -export -rfc \
  -keystore .direnv/secrets/macrodoc-play-upload.p12 \
  -alias macrodoc-play-upload \
  -file .direnv/secrets/macrodoc-play-upload-cert.pem
chmod 600 .direnv/secrets/macrodoc-play-upload-cert.pem
```

4. In `Google Play Console`, create the `Macrodoc` (`com.sealambda.macrodoc`) app with **automatic protection disabled** so Google does not inject proprietary installer checks (`AGENTS.md` §5).
5. Open **App signing -> Change app signing key -> Provide a copy of your app signing key**. Download `encryption_public_key.pem` and `pepk.jar`, then wrap the Master Release Key locally:

```bash
java -jar .direnv/secrets/pepk.jar \
  --keystore=.direnv/secrets/macrodoc-release-master.p12 \
  --alias=macrodoc-release \
  --output=.direnv/secrets/pepk-output.zip \
  --include-cert \
  --rsa-aes-encryption \
  --encryption-key-path=.direnv/secrets/encryption_public_key.pem
```

6. Upload `pepk-output.zip` as the encrypted app signing key and `macrodoc-play-upload-cert.pem` as the upload key certificate in `Google Play Console`, then save.
7. After confirming enrollment and cold-vault backup of `macrodoc-release-master.p12`, remove `pepk-output.zip` and `macrodoc-release-master.p12` from your daily workstation.
8. Build and verify a signed Google Play `AAB` offline:

```bash
m-android --aab --skip-diffoscope
```
