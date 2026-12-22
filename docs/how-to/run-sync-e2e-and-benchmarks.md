# How to Run Sync End-to-End Tests and Benchmarks

This guide covers running live local `Paperless-ngx` and `Git Smart HTTP + LFS` sync tests with `m-services`, and running synthetic or physical `C1–C8` competitor benchmarks with `m-bench`.

## 1. Run Live Sync End-to-End Tests (`m-services`)

`m-services` starts an isolated local stack with all volumes, state, and logs confined inside `.direnv/services/`:

- `Redis` + `Paperless-ngx` (`127.0.0.1:28000`) through `Apple container` (on macOS, using `--app-root .direnv/services/container/app-root` so host containers stay untouched) or `podman`/`docker` on Linux.
- Local `Git Smart HTTP + Git LFS Batch v1` server (`macrodoc_dev.services.git_http_lfs` on `127.0.0.1:22223`) backing both `SHA-1` and `SHA-256` bare repositories.

> [!NOTE]
> `m-services` pulls the Paperless-ngx and Redis images that `scripts/m-services.sh` pins, unless `.direnv/services/` already holds them. After an image update, run `m-services down` first, because `m-services up` starts an existing container again.

Run the full automated cycle (start services, run `live_paperless_e2e` and `live_git_http_lfs_e2e`, run `git fsck --full --strict`, and tear down with an `EXIT` trap):

```bash
m-services e2e
```

To manage the services manually:

```bash
m-services up
m-services status
m-services down
```

## 2. Run the Offline Synthetic Benchmark Gate (`m-bench self-test`)

`m-bench self-test` compiles synthetic `C1–C8` `Typst` sheets, runs the Rust pipeline and `macrodoc-bench-eval` neutral evaluator (`300 DPI` `pdftoppm`, `rxing`, `PP-OCRv5`, `GroundedExtraction`), verifies `veraPDF` compliance with the declared `PDF/A` flavour, and checks exact metric calculations offline:

```bash
m-bench self-test
```

## 3. Run the Physical Multi-App `C1–C8` Benchmark

1. **Generate printable torture sheets** (`3` per category = `24` fast tier, or `15` per category = `120` full tier):

   ```bash
   m-bench generate --docs-per-category 3 --out .direnv/benchmarks/run-01
   ```

   Categories cover `C1` folded tax tables, `C2` crumpled manifests, `C3` narrow `80 mm` thermal receipts, and `C4` two-page book spreads. They also cover `C5` glossy `MRZ` / `PDF417` cards, `C6` white-on-white border-free sheets, `C7` multi-format barcode sheets, and `C8` `ISO 12233` `MTF50` + highlighter/pencil/stamp sheets.

2. **Capture on a physical handset** across `macrodoc/`, `genius_scan/`, `vflat_scan/`, and optional `apple_notes/` subdirectories under `.direnv/benchmarks/run-01/` (never synthesize competitor PDFs).

3. **Score all contenders identically** (`veraPDF` against the `PDF/A` flavour that each file declares, `Poppler` exit status, `KB/page`, `pdftotext` and unified `300 DPI` `CER`/`WER`, critical-digit precision separating hallucination from abstention, barcode decode rate, baseline RMS, aspect error, and `MTF50`):

   ```bash
   m-bench score --run-dir .direnv/benchmarks/run-01 --min-docs 24
   ```

4. **Build a metadata-stripped 4-way double-blind review panel** (stripping PNG chunks down to `{IHDR, PLTE, tRNS, IDAT, IEND}` with `400%` crop strips). Rank human votes using Davidson Bradley-Terry MLE (`1,000`-resample `95%` bootstrap CIs):

   ```bash
   m-bench blind-pack --run-dir .direnv/benchmarks/run-01 --out-dir .direnv/benchmarks/run-01/panel
   m-bench bradley-terry --sheet .direnv/benchmarks/run-01/panel/rater1.csv --key .direnv/benchmarks/run-01/panel/sealed_key_map.json
   ```
