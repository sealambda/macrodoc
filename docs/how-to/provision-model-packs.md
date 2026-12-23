# How to Provision Model Packs

Zero `.onnx` or binary model weights live in Git ([`AGENTS.md`](../../AGENTS.md) invariant 5). `Macrodoc` distributes optional and core CV weights as signed deterministic `.tar.zst` packs (`Ed25519` / `minisign` with `pack=<id>` trusted-comment binding) verified before decompression and re-hashed on disk.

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

The trained `core-cv` page-detection weights are not published yet, so `m-models pack` stops on a fresh clone. To build the OCR pack anyway, allow an untrained `core-cv` placeholder:

```bash
MACRODOC_ALLOW_INIT_CORE_CV_PACK=1 m-models pack
```

On the phone, install only `ppocrv5-base`. The placeholder `core-cv` pack returns meaningless page edges.

Verify installed packs end-to-end against `live_models_e2e` (checking SHA-256 digests, the latency budgets in [Clean-Room Provenance and Budgets](../reference/cleanroom-provenance-and-budgets.md), and `PDF/A-3u` output):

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
3. Install `ppocrv5-base`. Install `core-cv` only if you trained it yourself. `macrodoc-engine::model_packs` streams each `.tar.zst` archive in `64 KiB` chunks into `<models_root>/.tmp/`, checks `SHA-256` and `Ed25519` (`pack=<id>`) before decompressing, and installs atomically with rollback on failure.

Stop the mirror when finished:

```bash
m-services packs-down
```

## 3. Air-Gapped Files, SAF, and USB-C Provisioning

- **iOS Files picker / USB-C:** Copy `.tar.zst`, `.manifest.json`, and the `.pub` key using `m-ios-deploy stage-packs` or import through **Settings -> Model Packs -> Import from Files**.
- **Android SAF:** Select `.tar.zst` + `.manifest.json` + `.pub` through **Settings -> Model Packs -> Import through SAF** (streamed in `64 KiB` chunks into temporary storage deleted in `finally`).
- **Opt-in bundled `core-cv` builds:** Pass `--bundle-core-cv` to `m-ios` or `m-android`; on launch, both apps atomically hydrate bundled `core-cv` files into `modelsRoot/core-cv` without overwriting an existing signed pack.
