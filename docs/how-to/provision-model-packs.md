# How to Provision Model Packs

Zero `.onnx` or binary model weights live in Git. `Macrodoc` distributes optional and core CV weights as signed deterministic `.tar.zst` packs (`Ed25519` / `minisign` with `pack=<id>` trusted-comment binding) verified before decompression and re-hashed on disk.

## 1. Hydrate Local Model Weights (`m-models`)

Download and verify the pinned upstream `Apache-2.0` OCR and layout models into `.direnv/models/`:

```bash
m-models hydrate
```

> [!NOTE]
> `m-models hydrate` downloads `PP-OCRv5` weights and the community-converted `stefanj0/PP-DocLayout-S-ONNX` export into `.direnv/models/`. Verify upstream model provenance before cutting a `v1.0.0` release.

Build deterministic signed `.tar.zst` archives and `catalog.json` (preferring locally trained weights in `.direnv/models/trained/core-cv/` when present):

```bash
m-models pack
```

Verify installed packs end-to-end against `live_models_e2e` (checking SHA-256 digests, `DocSegSession <= 8.0 ms`, `UvDocSession <= 25.0 ms`, and `PDF/A-3u` output):

```bash
m-models verify
```

You can also invoke the Rust pack tool directly:

```bash
cargo run --offline --locked --release -p macrodoc-tools --bin macrodoc-pack-tool -- --help
```

## 2. Pair a Mobile Device Over LAN QR (`m-services packs-up`)

Start the read-only local HTTP mirror serving `.direnv/models/packs/` (directory listing returns `403`, the server rejects symlinks and dotfiles, and `RFC1918` LAN IP selection skips link-local addresses):

```bash
m-services packs-up
```

The command prints a terminal QR code and a pairing URI:

```text
macrodoc-packs://http://<lan-ip>:<port>/catalog.json?pubkey=<urlenc_minisign>
```

On the phone (connected to local Wi-Fi):

1. Open **Settings -> Model Packs**.
2. Scan the QR code or paste the `macrodoc-packs://` URI to pin the mirror URL and `minisign` public key.
3. Install `core-cv` and `ppocrv5-base`. `macrodoc-engine::model_packs` streams each `.tar.zst` archive in `64 KiB` chunks into `<models_root>/.tmp/`, checks `SHA-256` and `Ed25519` (`pack=<id>`) before decompressing, and installs atomically with rollback on failure.

Stop the mirror when finished:

```bash
m-services packs-down
```

## 3. Air-Gapped Files, SAF, and USB-C Provisioning

- **iOS Files picker / USB-C:** Copy `.tar.zst`, `.manifest.json`, and the `.pub` key using `m-ios-deploy stage-packs` or import through **Settings -> Model Packs -> Import from Files**.
- **Android SAF:** Select `.tar.zst` + `.manifest.json` + `.pub` through **Settings -> Model Packs -> Import through SAF** (streamed in `64 KiB` chunks into temporary storage deleted in `finally`).
- **Bundled packs:** `m-ios` and `m-ios-deploy` put `ppocrv5-base` inside the iOS app by default, and `m-android --bundle-core-cv` puts `core-cv` inside the Android app. On launch, the app copies a bundled pack into `modelsRoot` in one atomic step and never overwrites an installed signed pack. iOS detects pages with Apple Vision and does not need `core-cv`.
