// SPDX-License-Identifier: MPL-2.0

use macrodoc_engine::pdf_import::{DangerousActionMode, PdfImportError, inspect_and_audit_pdf};

fn build_pdf(objects: &[&[u8]], trailer_extra: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.7\n");
    let mut offsets = Vec::with_capacity(objects.len());
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", idx + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_pos = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
    );
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R ", objects.len() + 1).as_bytes(),
    );
    out.extend_from_slice(trailer_extra);
    out.extend_from_slice(format!(">>\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes());
    out
}

#[test]
fn rejects_empty_user_password_encrypt_dictionary() {
    // Owner-password-only /Encrypt dict (empty user password): hayro-syntax parses without error,
    // so Macrodoc must still detect `/Encrypt` and fail closed with `EncryptedPdfNotSupported`.
    let pdf = build_pdf(
        &[
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>",
            b"<< /Filter /Standard /V 1 /R 2 /O (01234567890123456789012345678901) /U (01234567890123456789012345678901) /P -4 >>",
        ],
        b"/Encrypt 4 0 R ",
    );
    let err = inspect_and_audit_pdf(&pdf, DangerousActionMode::Reject).unwrap_err();
    assert_eq!(err, PdfImportError::EncryptedPdfNotSupported);
}

#[test]
fn allows_benign_openaction_destination_array_while_rejecting_action_dict() {
    let benign = build_pdf(
        &[
            b"<< /Type /Catalog /Pages 2 0 R /OpenAction [3 0 R /Fit] >>",
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>",
        ],
        b"",
    );
    let audit = inspect_and_audit_pdf(&benign, DangerousActionMode::Reject).unwrap();
    assert_eq!(audit.page_count, 1);

    let hostile = build_pdf(
        &[
            b"<< /Type /Catalog /Pages 2 0 R /OpenAction << /S /JavaScript /JS (1) >> >>",
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>",
        ],
        b"",
    );
    assert!(matches!(
        inspect_and_audit_pdf(&hostile, DangerousActionMode::Reject),
        Err(PdfImportError::DangerousActionRejected(_))
    ));
}

#[test]
fn detects_embedded_af_and_digital_signature_flags() {
    let signed_af_pdf = build_pdf(
        &[
            b"<< /Type /Catalog /Pages 2 0 R /AF [4 0 R] >>",
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>",
            b"<< /Type /Filespec /UF (data.xml) >>",
            b"<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange [0 1 2 3] >>",
        ],
        b"",
    );
    let audit = inspect_and_audit_pdf(&signed_af_pdf, DangerousActionMode::Reject).unwrap();
    assert!(audit.has_embedded_af);
    assert!(audit.has_digital_sig);
}
