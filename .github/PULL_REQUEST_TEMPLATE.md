# Pull Request

## Summary

- What changed and why (link any related issue or ADR).

## Verification Output

```text
# Paste commands and exit statuses run inside `nix develop --offline`:
# - nix flake check --no-write-lock-file --offline
# - m-check
# - m-pdfa
# - m-env-doctor
```

## Checklist

- [ ] Every commit carries a `DCO 1.1` `Signed-off-by:` trailer (`git commit -s`) and zero AI `Co-authored-by:` trailers.
- [ ] `m-check`, `m-env-doctor`, and `nix flake check --no-write-lock-file --offline` pass offline with zero host-path pollution.
- [ ] All new source files carry the `MPL-2.0` SPDX license header, and `REUSE.toml` lists all non-source files (`reuse lint` clean).
- [ ] Zero binary blobs (`.onnx`, `.gguf`, `.spv`, `.apk`, `.ipa`), non-`OSI` code dependencies, proprietary mobile SDKs, or unreviewed ML datasets added.
- [ ] Documentation (`docs/`, crate `README.md`, or `docs/decisions/` MADR ADR) updated where behavior or invariants changed.
- [ ] Platform scope respected (`iOS 27.0+` and `Pixel Android 17 / API 37` with zero legacy shims).
