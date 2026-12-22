# Security policy

Report a vulnerability privately. Never open a public issue, pull request, or discussion for it.

The [Sealambda security policy](https://github.com/sealambda/.github/blob/main/SECURITY.md) defines how to report, what to include, the response targets, coordinated disclosure, the good-faith rules, and credit. This page adds only what is specific to Macrodoc.

## How to report

Use [GitHub private vulnerability reporting](https://github.com/sealambda/macrodoc/security/advisories/new) on this repository. Name the affected crate, mobile target, or script, and the commit.

Never attach private scans, real API tokens, Apple Developer Team IDs, or device `UDIDs`.

## Supported versions

Macrodoc has no tagged release yet. Only the latest commit of `main` receives security fixes.

## In scope

The [security and threat model](docs/explanation/security-and-threat-model.md) describes the protected assets and the attackers. A break of one of these boundaries is a security bug:

- **Vault and keys** (`macrodoc-vault`): encrypted storage, backups, share ingress, key wiping on lock, and any plaintext that reaches flash.
- **Hostile input** (`macrodoc-engine`, `macrodoc-imaging`): PDF import limits, silent corruption of archived output, path traversal in sync paths, and barcode content that runs without the user's action.
- **Network and supply chain** (`macrodoc-engine`): TLS and pin validation, server-side request forgery, credentials sent to another origin, and model-pack signature checks.
- **Native boundaries and OS leakage** (`macrodoc-ffi`, `apps/ios`, `apps/android`): memory safety across the C ABI and JNI. Also document data that reaches OS backups, the photo library, system search indexes, or the keys of the share extension.

## Out of scope

- A device whose kernel is already compromised while the user views unlocked documents.
- A biometric or passcode unlock under duress.
- Vulnerabilities in a `Paperless-ngx` or Git server that the user operates.

## Audit status

No independent third party has audited Macrodoc. The maintainers review the code and run the offline static analysis that [`m-check`](docs/reference/cli-and-commands.md) describes.
