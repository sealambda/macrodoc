// SPDX-License-Identifier: MPL-2.0

//! Offline Ed25519 and `minisign` signature formats, key parsing, signing helpers, and
//! constant-memory `SHA-256` digest verification with `pack=<id>` trusted-comment binding.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use macrodoc_imaging::Sha256Digest;
use macrodoc_ml::model_registry::ModelPackError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Domain separation prefix for streaming SHA-256 minisign pack signatures.
const MINISIGN_SHA256_DOMAIN: &[u8] = b"macrodoc-pack-sha256-v1:";

/// Offline Ed25519 verifying key supporting raw 32-byte keys and standard `minisign` public keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackVerifyingKey {
    verifying_key: VerifyingKey,
    minisign_key_id: Option<[u8; 8]>,
}

impl PackVerifyingKey {
    pub fn from_ed25519_bytes(bytes: [u8; 32]) -> Result<Self, ModelPackError> {
        let verifying_key = VerifyingKey::from_bytes(&bytes)
            .map_err(|e| ModelPackError::InvalidSignatureFormat(format!("ed25519 pubkey: {e}")))?;
        Ok(Self {
            verifying_key,
            minisign_key_id: None,
        })
    }

    pub fn from_ed25519_hex(hex: &str) -> Result<Self, ModelPackError> {
        let raw = decode_hex_exact::<32>(hex.trim())?;
        Self::from_ed25519_bytes(raw)
    }

    /// Parses a `minisign` public key (either raw base64 `RW...` or two-line `untrusted comment: ...\nRW...`).
    /// Wire layout: `2B alg ("Ed") || 8B key_id || 32B Ed25519 public key`.
    pub fn from_minisign_pubkey(text: &str) -> Result<Self, ModelPackError> {
        let b64_line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
            .ok_or_else(|| {
                ModelPackError::InvalidSignatureFormat("empty minisign pubkey".into())
            })?;
        let decoded = base64_decode(b64_line)?;
        if decoded.len() != 42 || &decoded[0..2] != b"Ed" {
            return Err(ModelPackError::InvalidSignatureFormat(
                "invalid minisign public key header or length".into(),
            ));
        }
        let mut key_id = [0u8; 8];
        key_id.copy_from_slice(&decoded[2..10]);
        let mut pk_bytes = [0u8; 32];
        pk_bytes.copy_from_slice(&decoded[10..42]);
        let verifying_key = VerifyingKey::from_bytes(&pk_bytes).map_err(|e| {
            ModelPackError::InvalidSignatureFormat(format!("minisign ed25519 key: {e}"))
        })?;
        Ok(Self {
            verifying_key,
            minisign_key_id: Some(key_id),
        })
    }

    pub fn as_bytes(&self) -> [u8; 32] {
        self.verifying_key.to_bytes()
    }
}

/// Offline Ed25519 / `minisign` signing helper for release tooling and deterministic tests.
pub struct PackSigningKey {
    signing_key: SigningKey,
}

impl PackSigningKey {
    pub fn from_seed_bytes(seed: [u8; 32]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(&seed),
        }
    }

    pub fn verifying_key(&self, key_id: Option<[u8; 8]>) -> PackVerifyingKey {
        PackVerifyingKey {
            verifying_key: self.signing_key.verifying_key(),
            minisign_key_id: key_id,
        }
    }

    pub fn sign_ed25519_raw(&self, archive_bytes: &[u8]) -> PackSignature {
        let sig = self.signing_key.sign(archive_bytes);
        PackSignature::Ed25519Raw {
            signature_hex: encode_hex(&sig.to_bytes()),
        }
    }

    /// Exports a standard `minisign` public key (`untrusted comment: ...\n<base64>`).
    pub fn export_minisign_pubkey(&self, key_id: [u8; 8], comment: &str) -> String {
        let mut raw = Vec::with_capacity(42);
        raw.extend_from_slice(b"Ed");
        raw.extend_from_slice(&key_id);
        raw.extend_from_slice(&self.signing_key.verifying_key().to_bytes());
        format!("untrusted comment: {comment}\n{}\n", base64_encode(&raw))
    }

    fn build_minisign_text(
        &self,
        key_id: [u8; 8],
        payload_to_sign: &[u8],
        untrusted_comment: &str,
        trusted_comment: &str,
    ) -> String {
        let sig = self.signing_key.sign(payload_to_sign);
        let sig_bytes = sig.to_bytes();

        let mut payload = Vec::with_capacity(74);
        payload.extend_from_slice(b"Ed");
        payload.extend_from_slice(&key_id);
        payload.extend_from_slice(&sig_bytes);

        let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
        global_msg.extend_from_slice(&sig_bytes);
        global_msg.extend_from_slice(trusted_comment.as_bytes());
        let global_sig = self.signing_key.sign(&global_msg);

        format!(
            "untrusted comment: {untrusted_comment}\n{}\ntrusted comment: {trusted_comment}\n{}\n",
            base64_encode(&payload),
            base64_encode(&global_sig.to_bytes()),
        )
    }

    /// Signs `archive_bytes` in standard pure-Ed25519 `minisign` format (`"Ed"` alg + global trusted comment sig).
    pub fn sign_minisign(
        &self,
        key_id: [u8; 8],
        archive_bytes: &[u8],
        untrusted_comment: &str,
        trusted_comment: &str,
    ) -> PackSignature {
        let minisig_text =
            self.build_minisign_text(key_id, archive_bytes, untrusted_comment, trusted_comment);
        PackSignature::Minisign { minisig_text }
    }

    /// Signs `b"macrodoc-pack-sha256-v1:" || archive_sha256` in pure-Ed25519 `minisign` format
    /// so multi-hundred-megabyte packs verify in constant memory (`O(1)` RAM).
    pub fn sign_minisign_sha256(
        &self,
        key_id: [u8; 8],
        archive_sha256: &Sha256Digest,
        untrusted_comment: &str,
        trusted_comment: &str,
    ) -> PackSignature {
        let msg = domain_separated_sha256_message(archive_sha256);
        let minisig_text =
            self.build_minisign_text(key_id, &msg, untrusted_comment, trusted_comment);
        PackSignature::MinisignSha256 { minisig_text }
    }
}

fn domain_separated_sha256_message(archive_sha256: &Sha256Digest) -> Vec<u8> {
    let mut msg = Vec::with_capacity(MINISIGN_SHA256_DOMAIN.len() + 32);
    msg.extend_from_slice(MINISIGN_SHA256_DOMAIN);
    msg.extend_from_slice(&archive_sha256.0);
    msg
}

/// Cryptographic pack signature format (`Ed25519` raw, `minisign`, or streaming `minisign_sha256`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum PackSignature {
    Ed25519Raw { signature_hex: String },
    Minisign { minisig_text: String },
    MinisignSha256 { minisig_text: String },
}

fn verify_minisign_text(
    verifying_key: &PackVerifyingKey,
    minisig_text: &str,
    signed_payload: &[u8],
) -> Result<Option<String>, ModelPackError> {
    let lines: Vec<&str> = minisig_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() < 2 || !lines[0].starts_with("untrusted comment:") {
        return Err(ModelPackError::InvalidSignatureFormat(
            "minisign signature missing untrusted comment or signature line".into(),
        ));
    }
    let sig_packet = base64_decode(lines[1])?;
    if sig_packet.len() != 74 {
        return Err(ModelPackError::InvalidSignatureFormat(
            "minisign signature packet must be 74 bytes".into(),
        ));
    }
    if &sig_packet[0..2] != b"Ed" {
        return Err(ModelPackError::InvalidSignatureFormat(
            "only pure-Ed25519 ('Ed') minisign packets are supported".into(),
        ));
    }
    let mut pkt_key_id = [0u8; 8];
    pkt_key_id.copy_from_slice(&sig_packet[2..10]);
    if let Some(expected_id) = verifying_key.minisign_key_id
        && pkt_key_id != expected_id
    {
        return Err(ModelPackError::MinisignKeyIdMismatch);
    }
    let mut sig_bytes = [0u8; 64];
    sig_bytes.copy_from_slice(&sig_packet[10..74]);
    let sig = Signature::from_bytes(&sig_bytes);
    verifying_key
        .verifying_key
        .verify_strict(signed_payload, &sig)
        .map_err(|_| ModelPackError::SignatureVerificationFailed)?;

    // If trusted comment + global signature are present, verify those too (standard 4-line minisign).
    if lines.len() >= 4 {
        let Some(trusted_body) = lines[2].strip_prefix("trusted comment:") else {
            return Err(ModelPackError::InvalidSignatureFormat(
                "malformed minisign trusted comment line".into(),
            ));
        };
        let trusted_comment = trusted_body.trim_start();
        let global_sig_raw = base64_decode(lines[3])?;
        if global_sig_raw.len() != 64 {
            return Err(ModelPackError::InvalidSignatureFormat(
                "minisign global signature must be 64 bytes".into(),
            ));
        }
        let mut g_arr = [0u8; 64];
        g_arr.copy_from_slice(&global_sig_raw);
        let g_sig = Signature::from_bytes(&g_arr);
        let mut g_msg = Vec::with_capacity(64 + trusted_comment.len());
        g_msg.extend_from_slice(&sig_bytes);
        g_msg.extend_from_slice(trusted_comment.as_bytes());
        verifying_key
            .verifying_key
            .verify_strict(&g_msg, &g_sig)
            .map_err(|_| ModelPackError::SignatureVerificationFailed)?;
        Ok(Some(trusted_comment.to_owned()))
    } else if lines.len() == 3 {
        Err(ModelPackError::InvalidSignatureFormat(
            "truncated minisign signature missing global signature line".into(),
        ))
    } else {
        Ok(None)
    }
}

fn extract_signed_pack_id(trusted_comment: &str) -> Result<&str, ModelPackError> {
    let mut found: Option<&str> = None;
    for token in trusted_comment.split_whitespace() {
        if let Some(pack_val) = token.strip_prefix("pack=") {
            if pack_val.is_empty() || found.is_some() {
                return Err(ModelPackError::InvalidSignatureFormat(
                    "minisign trusted comment must contain a single non-empty pack=<id> token"
                        .into(),
                ));
            }
            found = Some(pack_val);
        }
    }
    found.ok_or_else(|| {
        ModelPackError::InvalidSignatureFormat(
            "minisign trusted comment missing required pack=<id> binding".into(),
        )
    })
}

/// Verifies `signature` against a streamed `SHA-256` archive digest in constant memory (`MinisignSha256` only)
/// and enforces that the signed `trusted comment` binds `pack=<expected_pack_id>`.
pub fn verify_pack_signature_for_digest(
    verifying_key: &PackVerifyingKey,
    signature: &PackSignature,
    archive_sha256: &Sha256Digest,
    expected_pack_id: &str,
) -> Result<(), ModelPackError> {
    match signature {
        PackSignature::MinisignSha256 { minisig_text } => {
            let msg = domain_separated_sha256_message(archive_sha256);
            let trusted_comment = verify_minisign_text(verifying_key, minisig_text, &msg)?
                .ok_or_else(|| {
                    ModelPackError::InvalidSignatureFormat(
                        "minisign_sha256 signature missing trusted comment with pack=<id> binding"
                            .into(),
                    )
                })?;
            let signed_pack_id = extract_signed_pack_id(&trusted_comment)?;
            if signed_pack_id != expected_pack_id {
                return Err(ModelPackError::SignatureVerificationFailed);
            }
            Ok(())
        }
        PackSignature::Ed25519Raw { .. } | PackSignature::Minisign { .. } => {
            Err(ModelPackError::InvalidSignatureFormat(
                "signature format signs raw archive bytes and requires full-archive verification"
                    .into(),
            ))
        }
    }
}

/// Verifies `signature` against `archive_bytes` and binds `pack=<expected_pack_id>` when signed.
pub fn verify_pack_signature_for_pack(
    verifying_key: &PackVerifyingKey,
    signature: &PackSignature,
    archive_bytes: &[u8],
    expected_pack_id: &str,
) -> Result<(), ModelPackError> {
    match signature {
        PackSignature::Ed25519Raw { signature_hex } => {
            let sig_bytes = decode_hex_exact::<64>(signature_hex.trim())?;
            let sig = Signature::from_bytes(&sig_bytes);
            verifying_key
                .verifying_key
                .verify_strict(archive_bytes, &sig)
                .map_err(|_| ModelPackError::SignatureVerificationFailed)
        }
        PackSignature::Minisign { minisig_text } => {
            let trusted = verify_minisign_text(verifying_key, minisig_text, archive_bytes)?;
            if let Some(comment) = trusted
                && comment.split_whitespace().any(|t| t.starts_with("pack="))
            {
                let signed_pack_id = extract_signed_pack_id(&comment)?;
                if signed_pack_id != expected_pack_id {
                    return Err(ModelPackError::SignatureVerificationFailed);
                }
            }
            Ok(())
        }
        PackSignature::MinisignSha256 { .. } => {
            let actual_digest = Sha256Digest(Sha256::digest(archive_bytes).into());
            verify_pack_signature_for_digest(
                verifying_key,
                signature,
                &actual_digest,
                expected_pack_id,
            )
        }
    }
}

fn decode_hex_exact<const N: usize>(hex: &str) -> Result<[u8; N], ModelPackError> {
    if hex.len() != N * 2 {
        return Err(ModelPackError::InvalidSignatureFormat(format!(
            "expected {} hex chars, got {}",
            N * 2,
            hex.len()
        )));
    }
    let mut out = [0u8; N];
    for (i, pair) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, ModelPackError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(ModelPackError::InvalidSignatureFormat(
            "non-hex character".into(),
        )),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

fn base64_encode(input: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(input)
}

fn base64_decode(input: &str) -> Result<Vec<u8>, ModelPackError> {
    use base64::Engine as _;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ModelPackError::InvalidSignatureFormat(
            "empty base64 payload".into(),
        ));
    }
    base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|e| ModelPackError::InvalidSignatureFormat(format!("invalid base64: {e}")))
}
