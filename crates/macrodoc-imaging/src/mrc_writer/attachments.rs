// SPDX-License-Identifier: MPL-2.0

//! `PDF/A-3u` (`ISO 19005-3 §6.8`) Associated File (`/AF` + `/Names /EmbeddedFiles`)
//! validation and deterministic `FlateDecode` stream serialization.

use std::collections::BTreeMap;
use std::io::Write;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use pdf_writer::types::AssociationKind;
use pdf_writer::{Date, Filter, Finish, Name, Pdf, Ref, Str, TextStr};
use sha2::{Digest, Sha256};

use super::PdfBuildError;

/// `ISO 19005-3 §6.8` `/AFRelationship` value for an embedded associated file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfAttachmentRelationship {
    Source,
    Data,
    Alternative,
    Supplement,
    Unspecified,
}

impl PdfAttachmentRelationship {
    pub(super) fn to_pdf_writer(self) -> AssociationKind {
        match self {
            Self::Source => AssociationKind::Source,
            Self::Data => AssociationKind::Data,
            Self::Alternative => AssociationKind::Alternative,
            Self::Supplement => AssociationKind::Supplement,
            Self::Unspecified => AssociationKind::Unspecified,
        }
    }
}

/// Opaque associated file embedded into a `PDF/A-3u` container via `/Names /EmbeddedFiles` and `/AF`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfAttachment {
    pub filename: String,
    /// Raw IANA MIME type (e.g. `"application/json"`). Do NOT pre-escape `/` as `#2F`;
    /// `pdf-writer`'s `Name::write` automatically hex-escapes `/` and `#`.
    pub mime_type: String,
    pub description: String,
    pub relationship: PdfAttachmentRelationship,
    pub bytes: Vec<u8>,
}

pub(super) fn validate_attachment(att: &PdfAttachment) -> Result<(), PdfBuildError> {
    if att.filename.is_empty()
        || att.filename.len() > 128
        || att.filename.contains('/')
        || att.filename.contains('\\')
        || att.filename.contains("..")
        || !att
            .filename
            .bytes()
            .all(|b| b.is_ascii_graphic() || b == b' ')
    {
        return Err(PdfBuildError::InvalidAttachment(format!(
            "invalid attachment filename: {:?}",
            att.filename
        )));
    }
    let Some((major, minor)) = att.mime_type.split_once('/') else {
        return Err(PdfBuildError::InvalidAttachment(format!(
            "invalid attachment MIME type: {:?}",
            att.mime_type
        )));
    };
    let valid_token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.' | b'_'))
    };
    if !valid_token(major) || !valid_token(minor) {
        return Err(PdfBuildError::InvalidAttachment(format!(
            "invalid attachment MIME type: {:?}",
            att.mime_type
        )));
    }
    if att.bytes.len() > i32::MAX as usize {
        return Err(PdfBuildError::InvalidAttachment(
            "attachment exceeds PDF 32-bit size field".to_owned(),
        ));
    }
    Ok(())
}

fn flate_compress_deterministic(raw: &[u8]) -> Result<Vec<u8>, PdfBuildError> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(6));
    enc.write_all(raw)
        .map_err(|e| PdfBuildError::InvalidAttachment(format!("flate compress failed: {e}")))?;
    enc.finish()
        .map_err(|e| PdfBuildError::InvalidAttachment(format!("flate finish failed: {e}")))
}

/// Emits sorted `EmbeddedFile` streams and matching `FileSpec` indirect objects, returning
/// `(filename, filespec_ref)` in ascending UTF-8 lexical order for `/Names /EmbeddedFiles` and `/AF`.
pub(super) fn emit_associated_files(
    pdf: &mut Pdf,
    alloc_ref: &mut impl FnMut() -> Ref,
    id_hasher: &mut Sha256,
    pdf_date: Date,
    attachments: &[PdfAttachment],
) -> Result<Vec<(String, Ref)>, PdfBuildError> {
    if attachments.is_empty() {
        return Ok(Vec::new());
    }

    let mut ordered: BTreeMap<&str, &PdfAttachment> = BTreeMap::new();
    for att in attachments {
        validate_attachment(att)?;
        if ordered.insert(att.filename.as_str(), att).is_some() {
            return Err(PdfBuildError::InvalidAttachment(format!(
                "duplicate attachment filename: {}",
                att.filename
            )));
        }
    }

    let mut refs = Vec::with_capacity(ordered.len());
    for (filename, att) in ordered {
        let compressed = flate_compress_deterministic(&att.bytes)?;
        let ef_ref = alloc_ref();
        let spec_ref = alloc_ref();

        id_hasher.update(filename.as_bytes());
        id_hasher.update(att.mime_type.as_bytes());
        id_hasher.update((att.bytes.len() as u64).to_le_bytes());
        id_hasher.update(&att.bytes);

        let mut ef = pdf.embedded_file(ef_ref, &compressed);
        // `pdf-writer::Name` automatically encodes `/` as `#2F` (`ISO 32000-1 §7.3.5`).
        ef.subtype(Name(att.mime_type.as_bytes()));
        ef.filter(Filter::FlateDecode);
        ef.params()
            .size(att.bytes.len() as i32)
            .creation_date(pdf_date)
            .modification_date(pdf_date);
        ef.finish();

        let mut fs = pdf.file_spec(spec_ref);
        fs.path(Str(filename.as_bytes()))
            .unic_file(TextStr(filename))
            .description(TextStr(&att.description))
            .association_kind(att.relationship.to_pdf_writer())
            .embedded_file_with_unicode(ef_ref);
        fs.finish();

        refs.push((filename.to_owned(), spec_ref));
    }

    Ok(refs)
}
