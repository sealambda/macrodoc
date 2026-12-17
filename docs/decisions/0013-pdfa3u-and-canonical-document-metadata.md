# `PDF/A-3u` Archival Container and Canonical `macrodoc.record.v1` Metadata

- **Status:** accepted
- **Date:** 2026-12-16
- **Amends:** [ADR-0004](0004-lossless-jbig2-seg39-and-pdfa2b-mrc.md), [ADR-0008](0008-split-key-vault-mdocstr2-and-hpke-ingress.md)
- **Scope:** `crates/macrodoc-imaging`, `crates/macrodoc-ml`, `crates/macrodoc-engine`, `crates/macrodoc-vault`, `scripts/m-pdfa.sh`

## Context and Problem Statement

`Macrodoc` previously emitted `PDF/A-2b` files with an invisible `3 Tr` OCR layer. It declared JSON and Markdown sidecar types for external Git repositories, but no code wrote them. That design discarded raw barcode byte payloads and kept no metadata with the document. Archival self-containment needs one canonical, machine-readable payload inside the PDF itself. We must not emit unverified OCR guesses as authoritative accounting XML (`Factur-X` / `ZUGFeRD`) or maintain a second PDF 2.0 (`PDF/A-4f`) writer before users need it.

## Decision Drivers

- Preserve deterministic, lossless `Segment Type 39` `JBIG2` `MRC` output and strict `OSI` license purity (`pdf-writer`, `hayro-syntax`).
- Guarantee valid Unicode text extraction (`ISO 19005-3` `PDF/A-3u`) and zero duplicate sidecar schemas across vault, Paperless-ngx, and Git `inbox/`.
- Keep strict epistemic separation: never serialize `CANDIDATE_PREFILL` guesses or fabricated values into the archival PDF attachment.
- Protect outbox sync metadata at rest with domain-separated cryptography owned exclusively by `macrodoc-vault`.

## Considered Options

- **Option 1:** Upgrade the archival container to `PDF/A-3u` (`ISO 19005-3`) with `/ToUnicode` sanitization and one `/AF` + `/Names /EmbeddedFiles` JSON attachment (`macrodoc.json`, schema `macrodoc.record.v1`, `/AFRelationship /Supplement`). Omit the invisible `GlyphLessFont` when zero text spans exist, exclude `CandidatePrefill` fields from `macrodoc.json`, and emit `NeedsReview` entries value-free. Capture raw barcode bytes (`rxing` `BYTE_SEGMENTS`), seal outbox metadata using an `HKDF` subkey derived from `K_job`, delete the unused JSON/Markdown sidecar types, and defer `PDF/A-4f`.
- **Option 2:** Emit synthetic `Factur-X` / `ZUGFeRD` (`EN 16931`) CII XML from receipt OCR.
- **Option 3:** Keep `PDF/A-2b` with external JSON/Markdown sidecars and add an experimental dual PDF 2.0 (`PDF/A-4f`) writer immediately.

## Decision Outcome

Chosen option: **Option 1**, because `PDF/A-3u` embeds `macrodoc.json` cleanly inside the existing PDF 1.7 `pdf-writer` pipeline while keeping 100% `veraPDF --flavour 3u` conformance and avoiding a second, external schema. Emitting legal e-invoicing XML (`Factur-X`) from OCR on paper receipts violates accounting provenance. Maintaining `PDF/A-4f` adds a second PDF version matrix without present user demand.

### Consequences

- Good, because `macrodoc.json` travels inside the archived PDF with deterministic `created_at` (matching the PDF builder timestamp) and 4-decimal rounding on `min_det_j`, `min_confidence`, and `bbox_norm`.
- Good, because `macrodoc-vault` remains the sole `aws-lc-rs` owner through `seal_outbox_job_meta` and `open_outbox_job_meta` (domain-separated `HKDF` subkey from `K_job`). Deleting the unused Git sidecar types removes dead code (`ArtifactKind::SidecarDoc`, `GitPushDocument`).
- Good, because Paperless-ngx sync resolves and tags `macrodoc:ocr-pending` and `macrodoc:ocr-review-needed` cleanly without requiring manual tag-creation opt-in.
- Bad, because some archives prefer `PDF/A-2`. The [German Federal Archives](https://www.bundesarchiv.de/assets/bundesarchiv/de/Downloads/Erklaerungen/2026-01-01_Empfehlungen_des_Bundesarchivs_zur_Anwendung_der_PDFA-Versionen.pdf) advise against `PDF/A-3` unless the embedded files are in a durable format. We accept this so that the extracted data stays with the document. The page rules are the same in both parts.
- Bad, because sharing a raw `PDF/A-3u` scan with third parties includes `macrodoc.json`, and this decision adds no step that removes it. [ADR-0014](0014-local-first-vault-viewing-and-clean-share.md) adds default-ON lossless `3u -> 2u` clean sharing.

### Verification Seam

- `./scripts/m-pdfa.sh` (`verapdf --flavour 3u` across 15 generated PDFs, `0 failedRules`, `0 failedChecks`, and Poppler `pdftoppm`).
- `macrodoc-imaging` `mrc_writer` tests, `macrodoc-engine` `document_record` and `outbox` tests, and `macrodoc-vault` `db` schema tests.
